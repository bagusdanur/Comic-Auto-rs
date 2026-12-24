use crate::ctd::{CtdConfig, assign_block_id, deduplicate_blocks, detect_tile_ctd};
use crate::tiling::{deduplicate_regions, retry_better, tile_ranges};
use anyhow::{Context, Result, anyhow};
use comic_core::{BBox, OcrRegion, OcrResult, resource::SystemSnapshot};
use image::{
    GrayImage, RgbImage,
    imageops::{self, FilterType},
};
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::Tensor;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OcrDetectorMode {
    /// Auto: uses Hybrid (PP-OCR lines + CTD-INT8 blocks & artwork pixel mask) when CTD model is present,
    /// else falls back to PP-OCR DBNet.
    Auto = 0,
    /// Hybrid: fast PP-OCR DBNet text lines + CTD-INT8 neural bubble blocks & artwork pixel mask
    /// (skips blank/art-only tiles automatically).
    Hybrid = 1,
    /// Standalone Comic Text Detector ONNX (uses CTD `det` head when available, else Hybrid).
    Ctd = 2,
    /// Ultra-fast pure PaddleOCR DBNet detector (zero CTD overhead).
    Ppocr = 3,
}

impl OcrDetectorMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "hybrid" | "ctd-hybrid" | "ctd_hybrid" => Self::Hybrid,
            "ctd" | "comic-text-detector" | "comic_text_detector" => Self::Ctd,
            "ppocr" | "paddle" | "dbnet" | "legacy" | "fast" => Self::Ppocr,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hybrid => "hybrid",
            Self::Ctd => "ctd",
            Self::Ppocr => "ppocr",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Hybrid,
            2 => Self::Ctd,
            3 => Self::Ppocr,
            _ => Self::Auto,
        }
    }
}

/// Source comic RAW language controlling OCR recognizer selection, vertical column handling,
/// and reading order (`Auto` / `En` / `Ko` / `Ja` / `Zh`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrLanguage {
    #[default]
    Auto,
    En,
    Ko,
    Ja,
    Zh,
}

impl OcrLanguage {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "en" | "eng" | "english" => Self::En,
            "ko" | "kr" | "kor" | "korean" | "korea" => Self::Ko,
            "ja" | "jp" | "jpn" | "japanese" | "jepang" => Self::Ja,
            "zh" | "cn" | "chs" | "cht" | "chinese" | "china" | "cina" | "mandarin" => Self::Zh,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::Ko => "ko",
            Self::Ja => "ja",
            Self::Zh => "zh",
        }
    }

    pub fn is_rtl(&self) -> bool {
        matches!(self, Self::Ja)
    }

    pub fn supports_vertical(&self) -> bool {
        matches!(self, Self::Ja | Self::Zh)
    }
}

#[derive(Debug, Clone)]
pub struct OcrEngineConfig {
    pub det_model_path: PathBuf,
    pub rec_model_path: PathBuf,
    pub dict_path: PathBuf,
    pub ko_rec_model_path: Option<PathBuf>,
    pub ko_dict_path: Option<PathBuf>,
    pub cls_model_path: Option<PathBuf>,
    pub ctd_model_path: Option<PathBuf>,
    pub detector_mode: OcrDetectorMode,
    pub intra_threads: usize,
    pub tile_height: u32,
    pub tile_overlap: u32,
    pub retry_confidence_below: f32,
    pub det_limit_side_len: u32,
    pub det_thresh: f32,
    pub det_box_thresh: f32,
    pub det_unclip_ratio: f32,
    pub ctd_cfg: CtdConfig,
    pub rec_img_height: u32,
    pub rec_max_width: u32,
    pub idle_unload_after: Duration,
}

impl Default for OcrEngineConfig {
    fn default() -> Self {
        Self {
            det_model_path: PathBuf::from("models/ocr/det.onnx"),
            rec_model_path: PathBuf::from("models/ocr/rec.onnx"),
            dict_path: PathBuf::from("models/ocr/dict.txt"),
            ko_rec_model_path: Some(PathBuf::from("models/ocr/ko/rec.onnx")),
            ko_dict_path: Some(PathBuf::from("models/ocr/ko/dict.txt")),
            cls_model_path: None,
            ctd_model_path: None,
            detector_mode: OcrDetectorMode::Auto,
            intra_threads: 2,
            tile_height: 1600,
            tile_overlap: 200,
            retry_confidence_below: 0.75,
            det_limit_side_len: 1600,
            det_thresh: 0.28,
            det_box_thresh: 0.45,
            det_unclip_ratio: 1.65,
            ctd_cfg: CtdConfig::default(),
            rec_img_height: 48,
            rec_max_width: 640,
            idle_unload_after: Duration::from_secs(180),
        }
    }
}

struct LoadedModels {
    det: Option<Session>,
    ctd: Option<Session>,
    rec: Session,
    dict: Vec<String>,
    ko_rec: Option<(Session, Vec<String>)>,
    last_used: Instant,
}

/// Lazy-loading, idle-unloading ONNX Runtime OCR engine.
/// Supports Hybrid (PP-OCR DBNet lines + CTD-INT8 blocks & artwork pixel mask),
/// standalone Comic Text Detector, and fast pure PP-OCR DBNet, paired with PP-OCRv5 CJK/EN
/// and optional Korean Hangul (`models/ocr/ko/rec.onnx`) recognition models.
pub struct OcrEngine {
    cfg: OcrEngineConfig,
    detector_mode: AtomicU8,
    models: Mutex<Option<LoadedModels>>,
}

impl OcrEngine {
    pub fn new(cfg: OcrEngineConfig) -> Self {
        let mode = cfg.detector_mode as u8;
        Self {
            cfg,
            detector_mode: AtomicU8::new(mode),
            models: Mutex::new(None),
        }
    }

    pub fn set_detector_mode(&self, mode: OcrDetectorMode) {
        self.detector_mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn detector_mode(&self) -> OcrDetectorMode {
        OcrDetectorMode::from_u8(self.detector_mode.load(Ordering::Relaxed))
    }

    pub fn ctd_model_present(&self) -> bool {
        self.cfg
            .ctd_model_path
            .as_ref()
            .is_some_and(|p| p.is_file())
    }

    pub fn ko_model_present(&self) -> bool {
        self.cfg
            .ko_rec_model_path
            .as_ref()
            .is_some_and(|p| p.is_file())
            && self
                .cfg
                .ko_dict_path
                .as_ref()
                .is_some_and(|p| p.is_file())
    }

    pub fn models_present(&self) -> bool {
        (self.cfg.det_model_path.is_file() || self.ctd_model_present())
            && self.cfg.rec_model_path.is_file()
            && self.cfg.dict_path.is_file()
    }

    /// Resolve effective `(need_det, need_ctd)` for the current runtime mode and source language.
    fn resolve_active_detectors(&self, lang: OcrLanguage) -> (bool, bool) {
        let has_ctd = self.ctd_model_present();
        let has_det = self.cfg.det_model_path.is_file();
        match self.detector_mode() {
            // For Japanese Manga, Auto enables Hybrid (PP-OCR + CTD-INT8) when CTD is present
            // so vertical manga speech bubbles & furigana get CTD's manga-trained block grouping.
            OcrDetectorMode::Auto => {
                if lang == OcrLanguage::Ja && has_ctd && has_det {
                    (true, true)
                } else if has_det {
                    (true, false)
                } else {
                    (false, has_ctd)
                }
            }
            OcrDetectorMode::Ppocr => (true, false),
            OcrDetectorMode::Hybrid => {
                if has_ctd && has_det {
                    (true, true)
                } else if has_ctd {
                    (false, true)
                } else {
                    (true, false)
                }
            }
            OcrDetectorMode::Ctd => {
                if has_ctd {
                    // Load det too if available in case `ctd-int8.onnx` lacks a `det` line head.
                    (has_det, true)
                } else {
                    (true, false)
                }
            }
        }
    }

    /// Release ONNX sessions if idle past `idle_unload_after`. Call from a periodic housekeeping task.
    pub fn unload_if_idle(&self) -> bool {
        let mut guard = self.models.lock();
        if let Some(ref loaded) = *guard {
            if loaded.last_used.elapsed() >= self.cfg.idle_unload_after {
                info!("Unloading idle OCR ONNX sessions to free RAM");
                *guard = None;
                return true;
            }
        }
        false
    }

    pub fn force_unload(&self) {
        *self.models.lock() = None;
    }

    fn load_rec_and_dict(
        env: &ort::environment::Environment,
        rec_path: &Path,
        dict_path: &Path,
        intra_threads: usize,
        label: &str,
    ) -> Result<(Session, Vec<String>)> {
        if !rec_path.is_file() {
            return Err(anyhow!(
                "OCR {label} rec ONNX model missing at {}",
                rec_path.display()
            ));
        }
        if !dict_path.is_file() {
            return Err(anyhow!(
                "OCR {label} character dictionary missing at {}",
                dict_path.display()
            ));
        }
        info!(
            rec = %rec_path.display(),
            threads = intra_threads,
            lang = label,
            "Loading ONNX OCR recognition session"
        );
        let rec = Session::builder(env)
            .map_err(|e| anyhow!("{e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow!("{e}"))?
            .with_intra_threads(intra_threads)
            .map_err(|e| anyhow!("{e}"))?
            .commit_from_file(rec_path)
            .map_err(|e| anyhow!("failed to load {label} rec model {}: {e}", rec_path.display()))?;

        let dict_raw = std::fs::read_to_string(dict_path)
            .with_context(|| format!("failed to read dict {}", dict_path.display()))?;
        let mut dict = vec![String::new()]; // index 0 = CTC blank
        for line in dict_raw.lines() {
            dict.push(line.trim_end_matches('\r').to_string());
        }
        // PP-OCR models append space at the end of dictionary
        dict.push(" ".to_string());
        Ok((rec, dict))
    }

    fn ensure_loaded<'a>(
        cfg: &OcrEngineConfig,
        need_det: bool,
        need_ctd: bool,
        need_ko: bool,
        slot: &'a mut Option<LoadedModels>,
    ) -> Result<&'a mut LoadedModels> {
        let env = comic_core::shared_ort_env()?;
        if slot.is_none() {
            let (rec, dict) = Self::load_rec_and_dict(
                &env,
                &cfg.rec_model_path,
                &cfg.dict_path,
                cfg.intra_threads,
                "default",
            )?;
            *slot = Some(LoadedModels {
                det: None,
                ctd: None,
                rec,
                dict,
                ko_rec: None,
                last_used: Instant::now(),
            });
        }

        let loaded = slot.as_mut().unwrap();

        if need_ko && loaded.ko_rec.is_none() {
            if let (Some(ko_rec_path), Some(ko_dict_path)) =
                (cfg.ko_rec_model_path.as_ref(), cfg.ko_dict_path.as_ref())
            {
                if ko_rec_path.is_file() && ko_dict_path.is_file() {
                    match Self::load_rec_and_dict(
                        &env,
                        ko_rec_path,
                        ko_dict_path,
                        cfg.intra_threads,
                        "korean",
                    ) {
                        Ok(pair) => loaded.ko_rec = Some(pair),
                        Err(err) => warn!(error = %err, "Failed to load Korean OCR rec model, falling back to default"),
                    }
                }
            }
        }

        if need_ctd && loaded.ctd.is_none() {
            if let Some(ref ctd_path) = cfg.ctd_model_path {
                if ctd_path.is_file() {
                    info!(
                        ctd = %ctd_path.display(),
                        threads = cfg.intra_threads,
                        "Loading Comic Text Detector ONNX session"
                    );
                    match Session::builder(&env)
                        .map_err(|e| anyhow!("{e}"))?
                        .with_optimization_level(GraphOptimizationLevel::Level1)
                        .map_err(|e| anyhow!("{e}"))?
                        .with_memory_pattern(false)
                        .map_err(|e| anyhow!("{e}"))?
                        .with_intra_threads(cfg.intra_threads)
                        .map_err(|e| anyhow!("{e}"))?
                        .commit_from_file(ctd_path)
                    {
                        Ok(sess) => {
                            loaded.ctd = Some(sess);
                        }
                        Err(err) => {
                            warn!(
                                ctd = %ctd_path.display(),
                                error = %err,
                                "Failed to load Comic Text Detector ONNX; falling back to PP-OCR DBNet"
                            );
                        }
                    }
                }
            }
        } else if !need_ctd {
            loaded.ctd = None;
        }

        if (need_det || loaded.ctd.is_none()) && loaded.det.is_none() {
            if !cfg.det_model_path.is_file() {
                return Err(anyhow!(
                    "OCR det ONNX model missing at {}",
                    cfg.det_model_path.display()
                ));
            }
            info!(
                det = %cfg.det_model_path.display(),
                threads = cfg.intra_threads,
                "Loading PP-OCR DBNet ONNX session"
            );
            let det = Session::builder(&env)
                .map_err(|e| anyhow!("{e}"))?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(|e| anyhow!("{e}"))?
                .with_intra_threads(cfg.intra_threads)
                .map_err(|e| anyhow!("{e}"))?
                .commit_from_file(&cfg.det_model_path)
                .map_err(|e| {
                    anyhow!(
                        "failed to load det model {}: {e}",
                        cfg.det_model_path.display()
                    )
                })?;
            loaded.det = Some(det);
        } else if !need_det && loaded.ctd.is_some() {
            loaded.det = None;
        }

        loaded.last_used = Instant::now();
        Ok(loaded)
    }

    /// Run full-page tiled OCR on an in-memory RGB image (discarding optional neural text mask).
    pub fn recognize_page(&self, img: &RgbImage) -> Result<OcrResult> {
        let (res, _) = self.recognize_page_with_mask(img)?;
        Ok(res)
    }

    /// Run full-page tiled OCR on an in-memory RGB image, also returning the full-page
    /// neural pixel-level text segmentation mask when Comic Text Detector ONNX is active.
    pub fn recognize_page_with_mask(&self, img: &RgbImage) -> Result<(OcrResult, Option<GrayImage>)> {
        self.recognize_page_for_language(img, OcrLanguage::Auto)
    }

    /// Run full-page tiled OCR tuned for `lang` (`Auto` / `En` / `Ko` / `Ja` / `Zh`):
    /// - `Ko` uses `models/ocr/ko/rec.onnx` + Hangul dictionary when installed.
    /// - `Ja` auto-enables Hybrid CTD block grouping and rotates vertical column crops.
    /// - `Zh` handles both horizontal and vertical column crops with PP-OCRv5 Hanzi dict.
    pub fn recognize_page_for_language(
        &self,
        img: &RgbImage,
        lang: OcrLanguage,
    ) -> Result<(OcrResult, Option<GrayImage>)> {
        let started = Instant::now();
        let (width, height) = img.dimensions();
        let mode = self.detector_mode();
        let (need_det, need_ctd) = self.resolve_active_detectors(lang);
        let need_ko = lang == OcrLanguage::Ko && self.ko_model_present();

        let mut guard = self.models.lock();
        let loaded = Self::ensure_loaded(&self.cfg, need_det, need_ctd, need_ko, &mut guard)?;
        let active_ctd = need_ctd && loaded.ctd.is_some();
        let active_hybrid = active_ctd && loaded.det.is_some() && mode != OcrDetectorMode::Ctd;
        let use_ko_rec = need_ko && loaded.ko_rec.is_some();
        let allow_vertical = lang.supports_vertical();

        let ranges = tile_ranges(height, self.cfg.tile_height, self.cfg.tile_overlap);

        let mut all_regions: Vec<OcrRegion> = Vec::new();
        let mut all_blocks: Vec<BBox> = Vec::new();
        let mut full_mask: Option<GrayImage> = if active_ctd {
            Some(GrayImage::new(width, height))
        } else {
            None
        };
        let mut next_idx = 1usize;

        for (top, bottom) in ranges {
            let tile_h = bottom - top;
            let tile = imageops::crop_imm(img, 0, top, width, tile_h).to_image();

            let boxes = if active_hybrid {
                // Hybrid: fast PP-OCR DBNet finds crisp lines first; run CTD-INT8 on tiles with text
                // (or always on Japanese manga pages so CTD recovers vertical speech bubbles!).
                let det_sess = loaded.det.as_mut().unwrap();
                let mut det_boxes = detect_boxes_dbnet(
                    det_sess,
                    &tile,
                    self.cfg.det_limit_side_len,
                    self.cfg.det_thresh,
                    self.cfg.det_box_thresh,
                    self.cfg.det_unclip_ratio,
                )?;
                if !det_boxes.is_empty() || lang == OcrLanguage::Ja {
                    let ctd_sess = loaded.ctd.as_mut().unwrap();
                    let out = detect_tile_ctd(ctd_sess, &tile, &self.cfg.ctd_cfg)?;
                    debug!(
                        top,
                        bottom,
                        ppocr_lines = det_boxes.len(),
                        ctd_blocks = out.block_boxes.len(),
                        "Tile Hybrid (PP-OCR + CTD) detections"
                    );
                    for b in &out.block_boxes {
                        let gb = BBox::new(b.x, b.y + top as i32, b.width, b.height).clamp(width, height);
                        if gb.width >= 6 && gb.height >= 6 {
                            all_blocks.push(gb);
                        }
                        // Recover compact stylized comic text blocks that PP-OCR DBNet missed
                        let recoverable = if lang == OcrLanguage::Ja {
                            b.width >= 14 && b.height >= 14 && b.width <= 120 && b.height <= 420
                        } else {
                            b.width >= 16 && b.height >= 12 && b.height <= 96
                        };
                        if recoverable {
                            let covered = det_boxes
                                .iter()
                                .any(|l| b.containment(l) >= 0.25 || b.iou(l) >= 0.15);
                            if !covered {
                                det_boxes.push(*b);
                            }
                        }
                    }
                    if let Some(ref mut fmask) = full_mask {
                        blend_tile_mask_max(fmask, &out.text_mask, top, width, height);
                    }
                }
                det_boxes
            } else if active_ctd {
                let ctd_sess = loaded.ctd.as_mut().unwrap();
                let out = detect_tile_ctd(ctd_sess, &tile, &self.cfg.ctd_cfg)?;
                debug!(
                    top,
                    bottom,
                    lines = out.line_boxes.len(),
                    blocks = out.block_boxes.len(),
                    "Tile standalone CTD detections"
                );
                for b in &out.block_boxes {
                    let gb = BBox::new(b.x, b.y + top as i32, b.width, b.height).clamp(width, height);
                    if gb.width >= 6 && gb.height >= 6 {
                        all_blocks.push(gb);
                    }
                }
                if let Some(ref mut fmask) = full_mask {
                    blend_tile_mask_max(fmask, &out.text_mask, top, width, height);
                }
                // If `ctd-int8.onnx` (no `det` head) was invoked in `Ctd` mode, pair with PP-OCR lines.
                if out.line_boxes.is_empty() && loaded.det.is_some() {
                    let det_sess = loaded.det.as_mut().unwrap();
                    detect_boxes_dbnet(
                        det_sess,
                        &tile,
                        self.cfg.det_limit_side_len,
                        self.cfg.det_thresh,
                        self.cfg.det_box_thresh,
                        self.cfg.det_unclip_ratio,
                    )?
                } else {
                    out.line_boxes
                }
            } else {
                let det_sess = loaded.det.as_mut().unwrap();
                let det_boxes = detect_boxes_dbnet(
                    det_sess,
                    &tile,
                    self.cfg.det_limit_side_len,
                    self.cfg.det_thresh,
                    self.cfg.det_box_thresh,
                    self.cfg.det_unclip_ratio,
                )?;
                debug!(top, bottom, count = det_boxes.len(), "Tile DBNet detections");
                det_boxes
            };

            let (rec_sess, rec_dict): (&mut Session, &[String]) = if use_ko_rec {
                let (s, d) = loaded.ko_rec.as_mut().unwrap();
                (s, d.as_slice())
            } else {
                (&mut loaded.rec, loaded.dict.as_slice())
            };

            for local_box in boxes {
                let global_box = BBox::new(
                    local_box.x,
                    local_box.y + top as i32,
                    local_box.width,
                    local_box.height,
                )
                .clamp(width, height);
                if global_box.width < 4 || global_box.height < 4 {
                    continue;
                }

                let crop = imageops::crop_imm(
                    img,
                    global_box.x as u32,
                    global_box.y as u32,
                    global_box.width as u32,
                    global_box.height as u32,
                )
                .to_image();

                let (mut text, mut conf) = recognize_crop_smart(
                    rec_sess,
                    rec_dict,
                    &crop,
                    self.cfg.rec_img_height,
                    self.cfg.rec_max_width,
                    allow_vertical,
                )?;

                // Low-confidence tight-crop retry (mirrors `translate_test.py`)
                if conf < self.cfg.retry_confidence_below && !text.is_empty() {
                    let tight_box = global_box.expand(4, 4, width, height);
                    if tight_box.width >= 6 && tight_box.height >= 6 {
                        let tight_crop = imageops::crop_imm(
                            img,
                            tight_box.x as u32,
                            tight_box.y as u32,
                            tight_box.width as u32,
                            tight_box.height as u32,
                        )
                        .to_image();
                        if let Ok((retry_text, retry_conf)) = recognize_crop_smart(
                            rec_sess,
                            rec_dict,
                            &tight_crop,
                            self.cfg.rec_img_height,
                            self.cfg.rec_max_width,
                            allow_vertical,
                        ) {
                            let old_letters =
                                text.chars().filter(|c| c.is_alphanumeric()).count();
                            let new_letters =
                                retry_text.chars().filter(|c| c.is_alphanumeric()).count();
                            if retry_better(new_letters, retry_conf, old_letters, conf) {
                                text = retry_text;
                                conf = retry_conf;
                            }
                        }
                    }
                }

                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                all_regions.push(OcrRegion {
                    id: format!("ocr-{:04}", next_idx),
                    text: trimmed.to_string(),
                    confidence: conf,
                    bbox: global_box,
                    polygon: vec![
                        [global_box.x, global_box.y],
                        [global_box.right(), global_box.y],
                        [global_box.right(), global_box.bottom()],
                        [global_box.x, global_box.bottom()],
                    ],
                    angle_deg: 0.0,
                    block_id: None,
                });
                next_idx += 1;
            }
        }

        loaded.last_used = Instant::now();
        drop(guard);

        let text_blocks = if active_ctd {
            deduplicate_blocks(all_blocks)
        } else {
            Vec::new()
        };
        let mut deduped = deduplicate_regions(all_regions);
        if !text_blocks.is_empty() {
            for r in &mut deduped {
                r.block_id = assign_block_id(&r.bbox, &text_blocks);
            }
        }

        let snap = SystemSnapshot::capture();
        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        let base_backend = if active_hybrid {
            "onnx-hybrid-ppocr-ctd-rust"
        } else if active_ctd {
            "onnx-ctd-ppocr-rust"
        } else {
            "onnx-ppocr-rust"
        };
        let backend = if use_ko_rec {
            format!("{base_backend}-ko")
        } else if lang != OcrLanguage::Auto {
            format!("{base_backend}-{}", lang.as_str())
        } else {
            base_backend.to_string()
        };

        let res = OcrResult {
            width,
            height,
            region_count: deduped.len(),
            seconds,
            peak_rss_mb: (snap.process_rss_mb * 10.0).round() / 10.0,
            backend,
            regions: deduped,
            text_blocks,
        };
        Ok((res, full_mask))
    }
}

fn blend_tile_mask_max(
    full_mask: &mut GrayImage,
    tile_mask: &GrayImage,
    top: u32,
    width: u32,
    height: u32,
) {
    let (mw, mh) = tile_mask.dimensions();
    let src_raw = tile_mask.as_raw();
    let dst_raw = full_mask.as_mut();
    let copy_w = (mw.min(width)) as usize;
    let copy_h = (mh.min(height.saturating_sub(top))) as usize;
    let w_stride = width as usize;
    let mw_stride = mw as usize;
    for ly in 0..copy_h {
        let dst_row = (top as usize + ly) * w_stride;
        let src_row = ly * mw_stride;
        for lx in 0..copy_w {
            let v = src_raw[src_row + lx];
            if v > dst_raw[dst_row + lx] {
                dst_raw[dst_row + lx] = v;
            }
        }
    }
}

/// Run DBNet text detection on one tile and return pixel bounding boxes.
fn detect_boxes_dbnet(
    session: &mut Session,
    tile: &RgbImage,
    limit_side_len: u32,
    thresh: f32,
    box_thresh: f32,
    unclip_ratio: f32,
) -> Result<Vec<BBox>> {
    let (src_w, src_h) = tile.dimensions();
    let max_side = src_w.max(src_h).max(1);
    let ratio = if max_side > limit_side_len {
        limit_side_len as f32 / max_side as f32
    } else {
        1.0
    };
    let resize_w = (((src_w as f32 * ratio).round() as u32).max(32) + 16) / 32 * 32;
    let resize_h = (((src_h as f32 * ratio).round() as u32).max(32) + 16) / 32 * 32;
    let resize_w = resize_w.max(32);
    let resize_h = resize_h.max(32);

    let resized = if resize_w == src_w && resize_h == src_h {
        tile.clone()
    } else {
        imageops::resize(tile, resize_w, resize_h, FilterType::Triangle)
    };

    // Build NCHW float32 tensor [1, 3, resize_h, resize_w]
    let hw = (resize_w as usize) * (resize_h as usize);
    let mut input_data = vec![0.0f32; 3 * hw];
    let raw = resized.as_raw();
    for i in 0..hw {
        let r = raw[i * 3] as f32 / 255.0;
        let g = raw[i * 3 + 1] as f32 / 255.0;
        let b = raw[i * 3 + 2] as f32 / 255.0;
        input_data[i] = (r - DET_MEAN[0]) / DET_STD[0];
        input_data[hw + i] = (g - DET_MEAN[1]) / DET_STD[1];
        input_data[2 * hw + i] = (b - DET_MEAN[2]) / DET_STD[2];
    }

    let tensor = Tensor::from_array((
        [1usize, 3, resize_h as usize, resize_w as usize],
        input_data,
    ))?;
    let input_name = session
        .inputs()
        .first()
        .map(|i| i.name().to_string())
        .unwrap_or_else(|| "x".to_string());

    let outputs = session.run(vec![(input_name, tensor)])?;
    let (_, first_val) = outputs
        .iter()
        .next()
        .ok_or_else(|| anyhow!("DBNet produced no output tensor"))?;
    let (shape, probs) = first_val.try_extract_tensor::<f32>()?;
    if shape.len() < 2 {
        return Ok(Vec::new());
    }
    let out_h = shape[shape.len() - 2] as usize;
    let out_w = shape[shape.len() - 1] as usize;
    if probs.len() < out_h * out_w {
        return Ok(Vec::new());
    }

    let scale_x = src_w as f32 / out_w as f32;
    let scale_y = src_h as f32 / out_h as f32;

    // Extract connected components over probability map > thresh
    let mut visited = vec![false; out_h * out_w];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();

    for y in 0..out_h {
        for x in 0..out_w {
            let idx = y * out_w + x;
            if visited[idx] || probs[idx] <= thresh {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));

            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);
            let mut sum_prob = 0.0f32;
            let mut count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                let cidx = cy * out_w + cx;
                sum_prob += probs[cidx];
                count += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < out_w && ny < out_h {
                        let nidx = ny * out_w + nx;
                        if !visited[nidx] && probs[nidx] > thresh {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            if count < 6 {
                continue;
            }
            let mean_score = sum_prob / count as f32;
            if mean_score < box_thresh {
                continue;
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 3.0 || bh < 3.0 {
                continue;
            }

            // DBNet Vatti-style unclip approximation: d = area * unclip / perimeter
            let area = bw * bh;
            let perim = 2.0 * (bw + bh);
            let expand = (area * (unclip_ratio - 1.0) / perim.max(1.0)).clamp(1.0, 14.0);

            let x1 = ((min_x as f32 - expand) * scale_x).floor() as i32;
            let y1 = ((min_y as f32 - expand) * scale_y).floor() as i32;
            let x2 = ((max_x as f32 + 1.0 + expand) * scale_x).ceil() as i32;
            let y2 = ((max_y as f32 + 1.0 + expand) * scale_y).ceil() as i32;

            let bbox = BBox::new(x1, y1, x2 - x1, y2 - y1).clamp(src_w, src_h);
            if bbox.width >= 6 && bbox.height >= 6 {
                boxes.push(bbox);
            }
        }
    }

    Ok(boxes)
}

/// Orientation-aware wrapper around `recognize_crop`:
/// When `allow_vertical` is true (`Ja` / `Zh`) and the crop is a tall vertical text column
/// (`height > width * 1.45`), rotates 90° counterclockwise (`rotate270`, matching PaddleOCR's
/// vertical recognition convention) and falls back/compares with unrotated if confidence is low.
fn recognize_crop_smart(
    session: &mut Session,
    dict: &[String],
    crop: &RgbImage,
    target_h: u32,
    max_w: u32,
    allow_vertical: bool,
) -> Result<(String, f32)> {
    let (cw, ch) = crop.dimensions();
    if allow_vertical && cw > 0 && (ch as f32) > (cw as f32 * 1.45) {
        let rotated = imageops::rotate270(crop);
        let (rot_text, rot_conf) = recognize_crop(session, dict, &rotated, target_h, max_w)?;
        if rot_conf >= 0.72 && !rot_text.trim().is_empty() {
            return Ok((rot_text, rot_conf));
        }
        let (raw_text, raw_conf) = recognize_crop(session, dict, crop, target_h, max_w)?;
        let rot_n = rot_text.chars().filter(|c| c.is_alphanumeric()).count();
        let raw_n = raw_text.chars().filter(|c| c.is_alphanumeric()).count();
        if retry_better(raw_n, raw_conf, rot_n, rot_conf) {
            return Ok((raw_text, raw_conf));
        }
        return Ok((rot_text, rot_conf));
    }
    recognize_crop(session, dict, crop, target_h, max_w)
}

/// Run CRNN / SVTR text recognition on a cropped text line image.
fn recognize_crop(
    session: &mut Session,
    dict: &[String],
    crop: &RgbImage,
    target_h: u32,
    max_w: u32,
) -> Result<(String, f32)> {
    let (cw, ch) = crop.dimensions();
    if cw == 0 || ch == 0 {
        return Ok((String::new(), 0.0));
    }
    let aspect = cw as f32 / ch as f32;
    let target_w = ((target_h as f32 * aspect).ceil() as u32).clamp(16, max_w);
    let resized = imageops::resize(crop, target_w, target_h, FilterType::Triangle);

    let hw = (target_w as usize) * (target_h as usize);
    let mut input_data = vec![0.0f32; 3 * hw];
    let raw = resized.as_raw();
    for i in 0..hw {
        // PP-OCR rec normalization: (pixel / 255.0 - 0.5) / 0.5 in BGR/RGB
        input_data[i] = (raw[i * 3] as f32 / 255.0 - 0.5) * 2.0;
        input_data[hw + i] = (raw[i * 3 + 1] as f32 / 255.0 - 0.5) * 2.0;
        input_data[2 * hw + i] = (raw[i * 3 + 2] as f32 / 255.0 - 0.5) * 2.0;
    }

    let tensor = Tensor::from_array((
        [1usize, 3, target_h as usize, target_w as usize],
        input_data,
    ))?;
    let input_name = session
        .inputs()
        .first()
        .map(|i| i.name().to_string())
        .unwrap_or_else(|| "x".to_string());

    let outputs = session.run(vec![(input_name, tensor)])?;
    let (_, first_val) = outputs
        .iter()
        .next()
        .ok_or_else(|| anyhow!("Rec ONNX produced no output tensor"))?;
    let (shape, logits) = first_val.try_extract_tensor::<f32>()?;
    if shape.len() != 3 {
        warn!(?shape, "Unexpected rec output tensor rank");
        return Ok((String::new(), 0.0));
    }
    let steps = shape[1] as usize;
    let classes = shape[2] as usize;

    // Greedy CTC decoding
    let mut text = String::new();
    let mut prev_idx = 0usize;
    let mut conf_sum = 0.0f32;
    let mut char_count = 0usize;

    for t in 0..steps {
        let row = &logits[t * classes..(t + 1) * classes];
        let mut best_idx = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (c, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_idx = c;
            }
        }
        if best_idx != 0 && best_idx != prev_idx {
            if let Some(ch) = dict.get(best_idx) {
                text.push_str(ch);
                // Convert logit to probability if not already softmaxed
                let prob = if best_val >= 0.0 && best_val <= 1.0001 {
                    best_val.clamp(0.0, 1.0)
                } else {
                    softmax_at(row, best_idx, best_val)
                };
                conf_sum += prob;
                char_count += 1;
            }
        }
        prev_idx = best_idx;
    }

    let mean_conf = if char_count > 0 {
        conf_sum / char_count as f32
    } else {
        0.0
    };
    Ok((text, mean_conf))
}

fn softmax_at(row: &[f32], idx: usize, max_val: f32) -> f32 {
    let denom: f32 = row.iter().map(|&v| (v - max_val).exp()).sum();
    if denom <= 0.0 {
        0.0
    } else {
        (row[idx] - max_val).exp() / denom
    }
}
