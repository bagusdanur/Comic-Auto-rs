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
    /// - `Auto` automatically probes Korean Hangul (`ko/rec.onnx`) when default recognition
    ///   yields low confidence or missing text, and detects JP/ZH scripts for downstream grouping/LLM.
    pub fn recognize_page_for_language(
        &self,
        img: &RgbImage,
        lang: OcrLanguage,
    ) -> Result<(OcrResult, Option<GrayImage>)> {
        let (res, mask, _detected) = self.recognize_page_with_auto_lang(img, lang)?;
        Ok((res, mask))
    }

    /// Same as `recognize_page_for_language`, also returning the effective/auto-detected `OcrLanguage`
    /// so multi-page jobs in `Auto` mode can lock onto Korean/Japanese/Chinese for remaining pages.
    pub fn recognize_page_with_auto_lang(
        &self,
        img: &RgbImage,
        lang: OcrLanguage,
    ) -> Result<(OcrResult, Option<GrayImage>, OcrLanguage)> {
        let started = Instant::now();
        let (width, height) = img.dimensions();
        let mode = self.detector_mode();
        let (need_det, need_ctd) = self.resolve_active_detectors(lang);
        let need_ko = lang == OcrLanguage::Ko && self.ko_model_present();

        let mut guard = self.models.lock();
        let loaded = Self::ensure_loaded(&self.cfg, need_det, need_ctd, need_ko, &mut guard)?;
        let active_ctd = need_ctd && loaded.ctd.is_some();
        let active_hybrid = active_ctd && loaded.det.is_some() && mode != OcrDetectorMode::Ctd;
        let mut use_ko_rec = need_ko && loaded.ko_rec.is_some();
        let allow_vertical = lang.supports_vertical();
        let auto_vertical_fallback = lang == OcrLanguage::Auto;

        let ranges = tile_ranges(height, self.cfg.tile_height, self.cfg.tile_overlap);

        let mut all_global_boxes: Vec<BBox> = Vec::new();
        let mut all_blocks: Vec<BBox> = Vec::new();
        let mut full_mask: Option<GrayImage> = if active_ctd {
            Some(GrayImage::new(width, height))
        } else {
            None
        };

        // Pass 1: Detect all text boxes across tiles
        for (top, bottom) in ranges {
            let tile_h = bottom - top;
            let tile = imageops::crop_imm(img, 0, top, width, tile_h).to_image();

            let boxes = if active_hybrid {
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
                        let gb = BBox::new(b.x, b.y + top as i32, b.width, b.height)
                            .clamp(width, height);
                        if gb.width >= 6 && gb.height >= 6 {
                            all_blocks.push(gb);
                        }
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
                    let gb = BBox::new(b.x, b.y + top as i32, b.width, b.height)
                        .clamp(width, height);
                    if gb.width >= 6 && gb.height >= 6 {
                        all_blocks.push(gb);
                    }
                }
                if let Some(ref mut fmask) = full_mask {
                    blend_tile_mask_max(fmask, &out.text_mask, top, width, height);
                }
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

            for local_box in boxes {
                let global_box = BBox::new(
                    local_box.x,
                    local_box.y + top as i32,
                    local_box.width,
                    local_box.height,
                )
                .clamp(width, height);
                if global_box.width >= 4 && global_box.height >= 4 {
                    all_global_boxes.push(global_box);
                }
            }
        }

        // Pass 2: Recognize crops with selected session
        let (mut all_regions, raw_records) = {
            let (rec_sess, rec_dict): (&mut Session, &[String]) = if use_ko_rec {
                let (s, d) = loaded.ko_rec.as_mut().unwrap();
                (s, d.as_slice())
            } else {
                (&mut loaded.rec, loaded.dict.as_slice())
            };
            recognize_boxes_with_session(
                img,
                &all_global_boxes,
                rec_sess,
                rec_dict,
                self.cfg.rec_img_height,
                self.cfg.rec_max_width,
                self.cfg.retry_confidence_below,
                allow_vertical,
                auto_vertical_fallback,
            )?
        };

        let mut detected_lang = lang;

        // Pass 2b (Auto mode only): If default EN/JP/ZH recognizer struggled (low confidence,
        // dropped boxes, or uncertain Hanzi) and Korean ONNX is installed, probe up to 5 largest
        // boxes with Korean PP-OCRv5. Zero overhead on clear English/Japanese/Chinese pages!
        if lang == OcrLanguage::Auto
            && self.ko_model_present()
            && should_probe_korean(&raw_records)
        {
            if loaded.ko_rec.is_none() {
                if let (Some(ko_rec_path), Some(ko_dict_path)) = (
                    self.cfg.ko_rec_model_path.as_ref(),
                    self.cfg.ko_dict_path.as_ref(),
                ) {
                    if let Ok(env) = comic_core::shared_ort_env() {
                        match Self::load_rec_and_dict(
                            &env,
                            ko_rec_path,
                            ko_dict_path,
                            self.cfg.intra_threads,
                            "korean",
                        ) {
                            Ok(pair) => loaded.ko_rec = Some(pair),
                            Err(err) => warn!(error = %err, "Failed to lazy-load Korean OCR model for Auto probe"),
                        }
                    }
                }
            }

            if let Some((ref mut ko_sess, ref ko_dict)) = loaded.ko_rec {
                let mut candidates: Vec<usize> = raw_records
                    .iter()
                    .enumerate()
                    .filter(|(_, (b, _, _))| b.width >= 14 && b.height >= 12)
                    .map(|(i, _)| i)
                    .collect();
                candidates.sort_by(|&a, &b| {
                    let aa = raw_records[a].0.width as i64 * raw_records[a].0.height as i64;
                    let bb = raw_records[b].0.width as i64 * raw_records[b].0.height as i64;
                    bb.cmp(&aa)
                });
                candidates.truncate(5);

                if !candidates.is_empty() {
                    let mut hangul_chars = 0usize;
                    let mut ko_conf_sum = 0.0f32;
                    let mut def_conf_sum = 0.0f32;
                    let mut ko_nonempty = 0usize;
                    let mut def_nonempty = 0usize;

                    for &ci in &candidates {
                        let (bbox, ref def_txt, def_conf) = raw_records[ci];
                        if !def_txt.trim().is_empty() && def_conf >= 0.45 {
                            def_nonempty += 1;
                            def_conf_sum += def_conf;
                        }
                        let crop = imageops::crop_imm(
                            img,
                            bbox.x as u32,
                            bbox.y as u32,
                            bbox.width as u32,
                            bbox.height as u32,
                        )
                        .to_image();
                        if let Ok((kt, kc)) = recognize_crop(
                            ko_sess,
                            ko_dict.as_slice(),
                            &crop,
                            self.cfg.rec_img_height,
                            self.cfg.rec_max_width,
                        ) {
                            let kt_trim = kt.trim();
                            if !kt_trim.is_empty() {
                                ko_nonempty += 1;
                                ko_conf_sum += kc;
                                hangul_chars += kt_trim
                                    .chars()
                                    .filter(|c| ('\u{AC00}'..='\u{D7A3}').contains(c))
                                    .count();
                            }
                        }
                    }

                    let n = candidates.len() as f32;
                    let ko_avg = ko_conf_sum / n;
                    let def_avg = def_conf_sum / n;
                    if hangul_chars >= 2
                        && ko_avg >= 0.72
                        && (ko_avg > def_avg + 0.08
                            || (ko_nonempty > def_nonempty && ko_avg >= 0.80))
                    {
                        info!(
                            probed = candidates.len(),
                            hangul_chars,
                            ko_avg = (ko_avg * 100.0).round() / 100.0,
                            def_avg = (def_avg * 100.0).round() / 100.0,
                            "Auto-detected Korean Hangul script; re-recognizing page with PP-OCRv5 Korean"
                        );
                        let (ko_regions, _) = recognize_boxes_with_session(
                            img,
                            &all_global_boxes,
                            ko_sess,
                            ko_dict.as_slice(),
                            self.cfg.rec_img_height,
                            self.cfg.rec_max_width,
                            self.cfg.retry_confidence_below,
                            false,
                            false,
                        )?;
                        all_regions = ko_regions;
                        use_ko_rec = true;
                        detected_lang = OcrLanguage::Ko;
                    }
                }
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

        if detected_lang == OcrLanguage::Auto {
            detected_lang = infer_script_language(&deduped);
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
        } else if detected_lang != OcrLanguage::Auto {
            format!("{base_backend}-{}", detected_lang.as_str())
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
        Ok((res, full_mask, detected_lang))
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
/// Recognize all detected global text boxes using `rec_sess` + `rec_dict` (with low-confidence
/// tight-crop retry), returning both valid `OcrRegion`s and raw per-box records for Auto probing.
#[allow(clippy::too_many_arguments)]
fn recognize_boxes_with_session(
    img: &RgbImage,
    global_boxes: &[BBox],
    rec_sess: &mut Session,
    rec_dict: &[String],
    rec_img_height: u32,
    rec_max_width: u32,
    retry_confidence_below: f32,
    allow_vertical: bool,
    auto_vertical_fallback: bool,
) -> Result<(Vec<OcrRegion>, Vec<(BBox, String, f32)>)> {
    let (width, height) = img.dimensions();
    let mut regions = Vec::with_capacity(global_boxes.len());
    let mut raw_records = Vec::with_capacity(global_boxes.len());
    let mut next_idx = 1usize;

    for &global_box in global_boxes {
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
            rec_img_height,
            rec_max_width,
            allow_vertical,
            auto_vertical_fallback,
        )?;

        let mut detected_angle_deg = 0.0f32;
        if conf < retry_confidence_below && !text.is_empty() {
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
                    rec_img_height,
                    rec_max_width,
                    allow_vertical,
                    auto_vertical_fallback,
                ) {
                    let old_letters = text.chars().filter(|c| c.is_alphanumeric()).count();
                    let new_letters = retry_text.chars().filter(|c| c.is_alphanumeric()).count();
                    if retry_better(new_letters, retry_conf, old_letters, conf) {
                        text = retry_text;
                        conf = retry_conf;
                    }
                }
            }
        }

        // Deskew retry for diagonally tilted single-line text (e.g. handwritten "I'm fine, haha.."
        // tilted ~16.5 deg inside a 263x115 axis-aligned DBNet box, which reads garbled at ~0.51).
        let aspect = global_box.width as f32 / global_box.height.max(1) as f32;
        if (text.trim().is_empty() || conf < 0.78)
            && global_box.width >= 60
            && global_box.height >= 36
            && (1.25..=5.5).contains(&aspect)
        {
            if let Some((deskew_text, deskew_conf, angle_deg)) = recognize_tilted_retry(
                img,
                global_box,
                rec_sess,
                rec_dict,
                rec_img_height,
                rec_max_width,
            ) {
                let old_letters = text.chars().filter(|c| c.is_alphanumeric()).count();
                let new_letters = deskew_text.chars().filter(|c| c.is_alphanumeric()).count();
                if (text.trim().is_empty() && deskew_conf >= 0.72 && new_letters >= 4)
                    || (deskew_conf >= 0.74
                        && deskew_conf >= conf + 0.10
                        && new_letters >= old_letters.max(4))
                    || retry_better(new_letters, deskew_conf, old_letters, conf)
                {
                    text = deskew_text;
                    conf = deskew_conf;
                    detected_angle_deg = angle_deg;
                }
            }
        }

        let trimmed = text.trim().to_string();
        raw_records.push((global_box, trimmed.clone(), conf));
        if trimmed.is_empty() {
            continue;
        }
        regions.push(OcrRegion {
            id: format!("ocr-{:04}", next_idx),
            text: trimmed,
            confidence: conf,
            bbox: global_box,
            polygon: vec![
                [global_box.x, global_box.y],
                [global_box.right(), global_box.y],
                [global_box.right(), global_box.bottom()],
                [global_box.x, global_box.bottom()],
            ],
            angle_deg: detected_angle_deg,
            block_id: None,
        });
        next_idx += 1;
    }
    Ok((regions, raw_records))
}

/// Decide whether default EN/JP/ZH recognition results in `Auto` mode look weak or uncertain
/// enough to warrant a lightweight Korean Hangul probe. Returns `false` immediately on clear
/// English, Japanese, or high-confidence Chinese pages (zero overhead).
fn should_probe_korean(records: &[(BBox, String, f32)]) -> bool {
    if records.is_empty() {
        return false;
    }
    let mut latin_chars = 0usize;
    let mut kana_chars = 0usize;
    let mut cjk_chars = 0usize;
    let mut valid_count = 0usize;
    let mut conf_sum = 0.0f32;

    for (_, txt, conf) in records {
        let t = txt.trim();
        if !t.is_empty() && *conf >= 0.45 {
            valid_count += 1;
            conf_sum += *conf;
        }
        for c in t.chars() {
            if c.is_ascii_alphabetic() {
                latin_chars += 1;
            } else if ('\u{3040}'..='\u{30FF}').contains(&c) {
                kana_chars += 1;
            } else if ('\u{4E00}'..='\u{9FFF}').contains(&c) {
                cjk_chars += 1;
            }
        }
    }

    let avg_conf = conf_sum / records.len() as f32;
    if kana_chars >= 3 {
        return false;
    }
    if valid_count * 2 >= records.len() && avg_conf >= 0.85 && latin_chars >= 6 {
        return false;
    }
    if valid_count * 2 >= records.len() && avg_conf >= 0.88 && cjk_chars >= 6 {
        return false;
    }
    true
}

/// Infer RAW script language from recognized regions when running in `OcrLanguage::Auto`.
fn infer_script_language(regions: &[OcrRegion]) -> OcrLanguage {
    let mut hangul = 0usize;
    let mut kana = 0usize;
    let mut hanzi = 0usize;
    let mut latin = 0usize;
    for r in regions {
        if r.confidence < 0.50 {
            continue;
        }
        for c in r.text.chars() {
            if ('\u{AC00}'..='\u{D7A3}').contains(&c) {
                hangul += 1;
            } else if ('\u{3040}'..='\u{30FF}').contains(&c) {
                kana += 1;
            } else if ('\u{4E00}'..='\u{9FFF}').contains(&c) {
                hanzi += 1;
            } else if c.is_ascii_alphabetic() {
                latin += 1;
            }
        }
    }
    if hangul >= 2 {
        OcrLanguage::Ko
    } else if kana >= 2 {
        OcrLanguage::Ja
    } else if hanzi >= 4 && hanzi > latin {
        OcrLanguage::Zh
    } else {
        OcrLanguage::Auto
    }
}

/// Recognize a cropped text region. When `allow_vertical` is true and the crop is vertically oriented
/// (`height > width * 1.45`), rotates 90° counterclockwise (`rotate270`, matching PaddleOCR's
/// vertical recognition convention) and falls back/compares with unrotated if confidence is low.
/// When `auto_vertical_fallback` is true (`Auto` mode), runs unrotated first and only tries
/// `rotate270` for clearly tall crops (`height > width * 1.65`) when unrotated confidence is low,
/// keeping rotated output only if it yields CJK/Kana characters at higher confidence.
fn recognize_crop_smart(
    session: &mut Session,
    dict: &[String],
    crop: &RgbImage,
    target_h: u32,
    max_w: u32,
    allow_vertical: bool,
    auto_vertical_fallback: bool,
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

    let (raw_text, raw_conf) = recognize_crop(session, dict, crop, target_h, max_w)?;

    // Vertical stacked upright Latin columns (e.g. `N / O / O / O / O / O / ...` in a tall narrow
    // English narration box): works in ALL language modes (`En`, `Auto`, `Ko`, etc.)!
    if cw >= 14
        && ch >= 120
        && (ch as f32) > (cw as f32 * 2.2)
        && (raw_text.trim().is_empty() || raw_conf < 0.72)
    {
        if let Some((v_text, v_conf)) =
            recognize_vertical_stacked_latin(session, dict, crop, target_h, max_w)
        {
            let v_alnum = v_text.chars().filter(|c| c.is_alphanumeric()).count();
            let raw_alnum = raw_text.chars().filter(|c| c.is_alphanumeric()).count();
            if v_alnum >= 3 && v_conf >= 0.70 && (raw_alnum < 3 || v_conf > raw_conf + 0.05) {
                return Ok((v_text, v_conf));
            }
        }
    }

    if auto_vertical_fallback
        && cw > 0
        && (ch as f32) > (cw as f32 * 1.65)
        && (raw_text.trim().is_empty() || raw_conf < 0.72)
    {
        let rotated = imageops::rotate270(crop);
        let (rot_text, rot_conf) = recognize_crop(session, dict, &rotated, target_h, max_w)?;
        let rot_cjk = rot_text
            .chars()
            .filter(|c| ('\u{3040}'..='\u{30FF}').contains(c) || ('\u{4E00}'..='\u{9FFF}').contains(c))
            .count();
        if rot_cjk >= 2 && rot_conf > raw_conf + 0.08 && rot_conf >= 0.70 {
            return Ok((rot_text, rot_conf));
        }
    }
    Ok((raw_text, raw_conf))
}

/// Slice a tall vertical column of upright stacked Latin glyphs (`N / O / O / O / ...`) into
/// individual character bands, arrange them left-to-right on a clean horizontal strip filled
/// with the local background color, and run ONE `recognize_crop` pass.
fn recognize_vertical_stacked_latin(
    session: &mut Session,
    dict: &[String],
    crop: &RgbImage,
    target_h: u32,
    max_w: u32,
) -> Option<(String, f32)> {
    let (cw, ch) = crop.dimensions();
    if cw < 12 || ch < 100 {
        return None;
    }
    // Estimate background median RGB from left & right border columns
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for y in (0..ch).step_by(2) {
        for x in [0, 1.min(cw - 1), cw.saturating_sub(2), cw - 1] {
            let p = crop.get_pixel(x, y);
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let bg = image::Rgb([rs[mid], gs[mid], bs[mid]]);
    let bg_luma = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;

    // Extract contiguous vertical ink bands (`y1..y2`) separated by background rows
    let mut bands: Vec<(u32, u32, u32, u32)> = Vec::new(); // (x1, y1, x2, y2)
    let mut in_band = false;
    let mut by1 = 0u32;
    let mut bx1 = cw;
    let mut bx2 = 0u32;
    for y in 0..ch {
        let mut row_min_x = cw;
        let mut row_max_x = 0u32;
        let mut ink_px = 0usize;
        for x in 0..cw {
            let p = crop.get_pixel(x, y);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            if (luma - bg_luma).abs() >= 48.0 {
                row_min_x = row_min_x.min(x);
                row_max_x = row_max_x.max(x);
                ink_px += 1;
            }
        }
        if ink_px >= 2 {
            if !in_band {
                in_band = true;
                by1 = y;
                bx1 = row_min_x;
                bx2 = row_max_x;
            } else {
                bx1 = bx1.min(row_min_x);
                bx2 = bx2.max(row_max_x);
            }
        } else if in_band {
            in_band = false;
            if y.saturating_sub(by1) >= 6 && bx2 >= bx1 + 2 {
                bands.push((bx1, by1, bx2 + 1, y));
            }
        }
    }
    if in_band && ch.saturating_sub(by1) >= 6 && bx2 >= bx1 + 2 {
        bands.push((bx1, by1, bx2 + 1, ch));
    }
    if bands.len() < 3 || bands.len() > 28 {
        return None;
    }

    let max_bh = bands.iter().map(|&(_, y1, _, y2)| y2 - y1).max().unwrap_or(20);
    let pad_x = 8u32;
    let pad_y = 10u32;
    let total_w: u32 =
        pad_x + bands.iter().map(|&(x1, _, x2, _)| (x2 - x1) + pad_x).sum::<u32>();
    let total_h = max_bh + pad_y * 2;
    if total_w < 32 || total_h < 16 {
        return None;
    }

    let mut strip = RgbImage::from_pixel(total_w, total_h, bg);
    let mut cur_x = pad_x;
    for &(x1, y1, x2, y2) in &bands {
        let bw = x2 - x1;
        let bh = y2 - y1;
        // Align letters on a common bottom baseline (keeps trailing `...` on baseline!)
        let dst_y = pad_y + (max_bh - bh);
        for ly in 0..bh {
            for lx in 0..bw {
                strip.put_pixel(cur_x + lx, dst_y + ly, *crop.get_pixel(x1 + lx, y1 + ly));
            }
        }
        cur_x += bw + pad_x;
    }

    let (mut txt, conf) = recognize_crop(session, dict, &strip, target_h, max_w).ok()?;
    let has_ascii_alpha = txt.chars().any(|c| c.is_ascii_alphabetic());
    let has_nonzero_digit = txt.chars().any(|c| matches!(c, '1'..='9'));
    if has_ascii_alpha && !has_nonzero_digit && txt.contains('0') {
        txt = txt.replace('0', "O");
    }
    Some((txt, conf))
}

/// Bilinearly rotate `src` around its center by `angle_deg` degrees (positive = clockwise),
/// filling out-of-bounds pixels with `bg`, and crop the central horizontal band of height `band_h`.
fn rotate_and_crop_center_band(
    src: &RgbImage,
    angle_deg: f32,
    band_h: u32,
    bg: image::Rgb<u8>,
) -> RgbImage {
    let (sw, sh) = src.dimensions();
    let rad = angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let cx = sw as f32 * 0.5;
    let cy = sh as f32 * 0.5;
    let out_w = sw.max(16);
    let out_h = band_h.clamp(16, sh.max(16));
    let out_cy = out_h as f32 * 0.5;
    let mut out = RgbImage::from_pixel(out_w, out_h, bg);

    for oy in 0..out_h {
        let dy = oy as f32 - out_cy;
        for ox in 0..out_w {
            let dx = ox as f32 - cx;
            // Inverse mapping for clockwise rotation by `angle_deg`
            let sx = dx * cos_a + dy * sin_a + cx;
            let sy = -dx * sin_a + dy * cos_a + cy;
            if sx >= 0.0 && sy >= 0.0 && sx < (sw - 1) as f32 && sy < (sh - 1) as f32 {
                let x0 = sx.floor() as u32;
                let y0 = sy.floor() as u32;
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;
                let p00 = src.get_pixel(x0, y0);
                let p10 = src.get_pixel(x0 + 1, y0);
                let p01 = src.get_pixel(x0, y0 + 1);
                let p11 = src.get_pixel(x0 + 1, y0 + 1);
                let mut rgb = [0u8; 3];
                for c in 0..3 {
                    let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                    let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                    rgb[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
                out.put_pixel(ox, oy, image::Rgb(rgb));
            }
        }
    }
    out
}

/// Deskew retry for diagonally tilted single-line handwritten/callout text (e.g. `"I'm fine, haha.."`
/// tilted +16.5 deg inside an axis-aligned 263x115 DBNet box). Returns `(text, conf, text_angle_deg)`
/// where `text_angle_deg` is the estimated clockwise tilt angle of the original text.
fn recognize_tilted_retry(
    img: &RgbImage,
    bbox: BBox,
    session: &mut Session,
    dict: &[String],
    target_h: u32,
    max_w: u32,
) -> Option<(String, f32, f32)> {
    let (w, h) = img.dimensions();
    let pad = bbox.expand(10, 10, w, h);
    if pad.width < 40 || pad.height < 28 {
        return None;
    }
    let crop = imageops::crop_imm(
        img,
        pad.x as u32,
        pad.y as u32,
        pad.width as u32,
        pad.height as u32,
    )
    .to_image();

    // Estimate local background color from the crop's 4 corners
    let (cw, ch) = crop.dimensions();
    let corners = [
        crop.get_pixel(0, 0),
        crop.get_pixel(cw - 1, 0),
        crop.get_pixel(0, ch - 1),
        crop.get_pixel(cw - 1, ch - 1),
    ];
    let bg = image::Rgb([
        (corners.iter().map(|p| p[0] as u32).sum::<u32>() / 4) as u8,
        (corners.iter().map(|p| p[1] as u32).sum::<u32>() / 4) as u8,
        (corners.iter().map(|p| p[2] as u32).sum::<u32>() / 4) as u8,
    ]);

    let band_h = ((bbox.height as f32 * 0.56).round() as u32).clamp(30, ch);
    let mut best: Option<(String, f32, f32, f32)> = None; // (text, conf, orig_angle, score)

    for &rot_deg in &[-20.0f32, -15.0, -10.0, 10.0, 15.0, 20.0] {
        let deskewed = rotate_and_crop_center_band(&crop, rot_deg, band_h, bg);
        if let Ok((txt, conf)) = recognize_crop(session, dict, &deskewed, target_h, max_w) {
            let trimmed = txt.trim().to_string();
            let letters = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
            if letters >= 3 && conf >= 0.65 {
                let score = conf * (1.0 + (letters.min(24) as f32) * 0.03);
                if best.as_ref().is_none_or(|b| score > b.3) {
                    best = Some((trimmed, conf, -rot_deg, score));
                }
            }
        }
    }

    best.map(|(t, c, a, _)| (t, c, a))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_reg(text: &str, conf: f32) -> OcrRegion {
        OcrRegion {
            id: "ocr-0001".into(),
            text: text.into(),
            confidence: conf,
            bbox: BBox::new(10, 10, 120, 32),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        }
    }

    #[test]
    fn korean_probe_skips_clear_english_and_triggers_on_korean_misreads() {
        let bb = BBox::new(10, 10, 200, 40);
        // Clear English: skip Korean probe (0ms overhead)
        let en = vec![
            (bb, "ARE YOU SURE ABOUT THIS?".into(), 0.96),
            (bb, "YES, LET'S GO!".into(), 0.94),
        ];
        assert!(!should_probe_korean(&en));

        // Korean misread by default model as low-confidence Hanzi (actual Ch.6 failure pattern!)
        let ko_misread = vec![
            (bb, "召叶证.".into(), 0.51),
            (bb, "引，对引！".into(), 0.64),
            (bb, String::new(), 0.0),
        ];
        assert!(should_probe_korean(&ko_misread));

        // Clear Japanese Kana: skip Korean probe
        let ja = vec![
            (bb, "お兄ちゃん待ってよ！".into(), 0.92),
            (bb, "どこへ行くの？".into(), 0.95),
        ];
        assert!(!should_probe_korean(&ja));
    }

    #[test]
    fn infer_script_language_distinguishes_ko_ja_zh_and_en() {
        assert_eq!(
            infer_script_language(&[mk_reg("김서아 아빠 정치인", 0.98)]),
            OcrLanguage::Ko
        );
        assert_eq!(
            infer_script_language(&[mk_reg("お兄ちゃん待ってよ！", 0.93)]),
            OcrLanguage::Ja
        );
        assert_eq!(
            infer_script_language(&[mk_reg("师兄，快跑！魔兽来了！", 0.99)]),
            OcrLanguage::Zh
        );
        assert_eq!(
            infer_script_language(&[mk_reg("WHAT ARE YOU DOING HERE?", 0.96)]),
            OcrLanguage::Auto
        );
    }
}

