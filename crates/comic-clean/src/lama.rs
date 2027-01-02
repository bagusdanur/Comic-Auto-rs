use crate::mask::{
    build_glyph_mask_with_neural_and_siblings, detect_enclosed_bubble_ghost_mask,
};
use anyhow::{Result, anyhow};
use comic_core::{
    BBox, DialogueGroup, RemovalGroupReport, RemovalReport, SurfaceKind, SurfaceMap, SurfaceRegion,
};
use image::{
    Rgb, RgbImage,
    imageops::{self, FilterType},
};
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::Tensor;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InpaintBackend {
    /// Prefer MI-GAN ONNX (27 MB, 3-5x faster on CPU) when present, else LaMa ONNX.
    Auto = 0,
    /// Force MI-GAN ONNX (falls back to LaMa if MI-GAN file missing).
    Migan = 1,
    /// Force LaMa ONNX (falls back to MI-GAN if LaMa file missing).
    Lama = 2,
}

impl InpaintBackend {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "migan" | "mi-gan" | "fast" => Self::Migan,
            "lama" | "lama-fp32" | "heavy" => Self::Lama,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Migan => "migan",
            Self::Lama => "lama",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Migan,
            2 => Self::Lama,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CleanEngineConfig {
    pub lama_model_path: PathBuf,
    pub migan_model_path: Option<PathBuf>,
    pub preferred_backend: InpaintBackend,
    pub intra_threads: usize,
    pub idle_unload_after: Duration,
    pub max_lama_patch_side: u32,
    pub max_migan_patch_side: u32,
    pub strict_artwork_inpaint: bool,
}

impl Default for CleanEngineConfig {
    fn default() -> Self {
        Self {
            lama_model_path: PathBuf::from("models/lama.onnx"),
            migan_model_path: None,
            preferred_backend: InpaintBackend::Auto,
            intra_threads: 2,
            idle_unload_after: Duration::from_secs(180),
            max_lama_patch_side: 512,
            max_migan_patch_side: 768,
            strict_artwork_inpaint: true,
        }
    }
}

struct LoadedSession {
    session: Session,
    last_used: Instant,
}

/// Unified in-process cleaning & neural ONNX inpainting engine (MI-GAN 512 + LaMa).
/// Supports dynamic runtime switching between fast CPU MI-GAN (~27 MB) and heavy LaMa (~197 MB).
pub struct CleanEngine {
    cfg: CleanEngineConfig,
    preferred_backend: AtomicU8,
    lama: Mutex<Option<LoadedSession>>,
    migan: Mutex<Option<LoadedSession>>,
}

impl CleanEngine {
    pub fn new(cfg: CleanEngineConfig) -> Self {
        let pref = cfg.preferred_backend as u8;
        Self {
            cfg,
            preferred_backend: AtomicU8::new(pref),
            lama: Mutex::new(None),
            migan: Mutex::new(None),
        }
    }

    pub fn set_preferred_backend(&self, backend: InpaintBackend) {
        self.preferred_backend.store(backend as u8, Ordering::Relaxed);
    }

    pub fn preferred_backend(&self) -> InpaintBackend {
        InpaintBackend::from_u8(self.preferred_backend.load(Ordering::Relaxed))
    }

    pub fn lama_model_present(&self) -> bool {
        self.cfg.lama_model_path.is_file()
    }

    pub fn migan_model_present(&self) -> bool {
        self.cfg
            .migan_model_path
            .as_ref()
            .is_some_and(|p| p.is_file())
    }

    pub fn any_neural_inpaint_present(&self) -> bool {
        self.migan_model_present() || self.lama_model_present()
    }

    pub fn active_inpaint_mode_label(&self) -> &'static str {
        match self.preferred_backend() {
            InpaintBackend::Lama => {
                if self.lama_model_present() {
                    "rust-lama-onnx-inprocess"
                } else if self.migan_model_present() {
                    "rust-migan-onnx-inprocess"
                } else {
                    "rust-deterministic"
                }
            }
            InpaintBackend::Auto | InpaintBackend::Migan => {
                if self.migan_model_present() {
                    "rust-migan-onnx-inprocess"
                } else if self.lama_model_present() {
                    "rust-lama-onnx-inprocess"
                } else {
                    "rust-deterministic"
                }
            }
        }
    }

    pub fn unload_if_idle(&self) -> bool {
        let mut unloaded = false;
        {
            let mut guard = self.lama.lock();
            if let Some(ref loaded) = *guard {
                if loaded.last_used.elapsed() >= self.cfg.idle_unload_after {
                    info!("Unloading idle LaMa ONNX session to free RAM");
                    *guard = None;
                    unloaded = true;
                }
            }
        }
        {
            let mut guard = self.migan.lock();
            if let Some(ref loaded) = *guard {
                if loaded.last_used.elapsed() >= self.cfg.idle_unload_after {
                    info!("Unloading idle MI-GAN ONNX session to free RAM");
                    *guard = None;
                    unloaded = true;
                }
            }
        }
        unloaded
    }

    pub fn force_unload(&self) {
        *self.lama.lock() = None;
        *self.migan.lock() = None;
    }

    /// Clean all dialogue groups on `source` in-memory and return `(cleaned_image, debug_mask, report)`.
    /// Strictly guarantees zero pixel modifications outside the allowed glyph mask.
    pub fn clean_page(
        &self,
        source: &RgbImage,
        groups: &[DialogueGroup],
        surface_map: &SurfaceMap,
    ) -> Result<(RgbImage, image::GrayImage, RemovalReport)> {
        self.clean_page_with_text_mask(source, groups, surface_map, None)
    }

    /// Variant of `clean_page` that also accepts an optional full-page neural pixel-level text mask
    /// from Comic Text Detector (`seg` head) to refine artwork and bubble glyph masking.
    pub fn clean_page_with_text_mask(
        &self,
        source: &RgbImage,
        groups: &[DialogueGroup],
        surface_map: &SurfaceMap,
        neural_text_mask: Option<&image::GrayImage>,
    ) -> Result<(RgbImage, image::GrayImage, RemovalReport)> {
        let started = Instant::now();
        let (w, h) = source.dimensions();
        let mut cleaned = source.clone();
        let mut global_mask = image::GrayImage::new(w, h);

        let surface_by_id: HashMap<&str, &SurfaceRegion> = surface_map
            .regions
            .iter()
            .map(|r| (r.group_id.as_str(), r))
            .collect();

        let mut results = Vec::with_capacity(groups.len());
        let mut total_changed = 0usize;
        let mut allowed_mask_pixels = 0usize;
        let mut inpaint_batches = 0usize;

        for group in groups {
            let Some(surface) = surface_by_id.get(group.id.as_str()).copied() else {
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    method: "preserved".to_string(),
                    reason: Some("MISSING_SURFACE".to_string()),
                    changed_pixels: 0,
                    bbox: group.bbox,
                });
                continue;
            };

            if group.is_promo || surface.kind == SurfaceKind::SourceCredit {
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    method: "preserved".to_string(),
                    reason: Some("DEFER_SOURCE_BRANDING".to_string()),
                    changed_pixels: 0,
                    bbox: group.bbox,
                });
                continue;
            }

            let trimmed_tl = group.translation.trim();
            if trimmed_tl.is_empty() {
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    method: "preserved".to_string(),
                    reason: Some("NO_TRANSLATION".to_string()),
                    changed_pixels: 0,
                    bbox: group.bbox,
                });
                continue;
            }

            // Preserve pixel-for-pixel when LLM kept text identical to OCR source (ignoring case,
            // hyphens, spaces, punctuation, or 1-char stylized OCR misreads like "TAEWOO!" -> "Jae-woo!"),
            // or when a tiny SFX fragment sits directly on complex artwork.
            let norm_src = comic_core::normalize_alnum_lower(&group.text);
            let norm_tl = comic_core::normalize_alnum_lower(trimmed_tl);
            if norm_src == norm_tl
                || comic_core::is_identical_latin_text(&group.text, trimmed_tl)
                || (group.is_sfx && surface.kind == SurfaceKind::Artwork)
            {
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    method: "preserved".to_string(),
                    reason: Some("SOURCE_PRESERVED".to_string()),
                    changed_pixels: 0,
                    bbox: group.bbox,
                });
                continue;
            }

            // Preserve giant stylized graphic chapter title logos (both on complex artwork and
            // on white chapter-title splash headers, e.g. "PSYCHO APARTMENT" brush-stroke logos
            // partially misread as "APARTMENT 仁 一十 ア") so partial OCR boxes never mangle them.
            if !surface.is_enclosed {
                let max_line_h = group
                    .region_bboxes
                    .iter()
                    .map(|b| b.height)
                    .max()
                    .unwrap_or(group.bbox.height);
                let wide_logo = group.bbox.width as f32 >= w as f32 * 0.55 && group.bbox.height >= 140;
                let has_latin = group.text.chars().any(|c| c.is_ascii_alphabetic());
                let has_cjk = group
                    .text
                    .chars()
                    .any(|c| matches!(c as u32, 0x3040..=0x30FF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF));
                let word_count = group.text.split_whitespace().count();
                if wide_logo && max_line_h >= 65 && ((has_latin && has_cjk) || word_count <= 4) {
                    results.push(RemovalGroupReport {
                        id: group.id.clone(),
                        status: "PRESERVED".to_string(),
                        method: "preserved".to_string(),
                        reason: Some("TITLE_LOGO_PRESERVED".to_string()),
                        changed_pixels: 0,
                        bbox: group.bbox,
                    });
                    continue;
                }
            }

            let fill_luma = crate::surface::rgb_luma(surface.fill_rgb);
            let is_enclosed_flat =
                surface.is_enclosed && surface.safe_for_flat_fill && surface.interior_mask.is_some();
            let is_tinted_chat_bubble = is_enclosed_flat
                && !surface.is_dark
                && (165.0..=244.0).contains(&fill_luma)
                && surface.interior_bbox.height <= 165
                && surface.interior_bbox.width <= 460;
            let work_box = if is_enclosed_flat {
                surface.interior_bbox.clamp(w, h)
            } else {
                group.bbox.expand(10, 10, w, h)
            };
            let clean_sub_boxes: Vec<BBox> = if is_tinted_chat_bubble {
                vec![surface.interior_bbox.clamp(w, h)]
            } else {
                group.region_bboxes.clone()
            };
            let sibling_bboxes: Vec<BBox> = if is_enclosed_flat {
                groups
                    .iter()
                    .filter(|other| other.id != group.id && !other.is_promo)
                    .map(|other| other.bbox)
                    .collect()
            } else {
                Vec::new()
            };
            let dilation = if surface.eligible_for_lama
                || (is_enclosed_flat && !surface.is_dark && fill_luma >= 248.0)
            {
                4
            } else {
                3
            };
            let (mask, mask_count) = build_glyph_mask_with_neural_and_siblings(
                source,
                work_box,
                group.bbox,
                &clean_sub_boxes,
                surface,
                dilation,
                neural_text_mask,
                &sibling_bboxes,
            );

            if mask_count == 0 {
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    method: "preserved".to_string(),
                    reason: Some("EMPTY_GLYPH_MASK".to_string()),
                    changed_pixels: 0,
                    bbox: group.bbox,
                });
                continue;
            }

            let mw = work_box.width as usize;
            let mh = work_box.height as usize;

            // Record allowed pixels in global mask
            for ly in 0..mh {
                for lx in 0..mw {
                    if mask[ly * mw + lx] > 0 {
                        let gx = work_box.x as u32 + lx as u32;
                        let gy = work_box.y as u32 + ly as u32;
                        if gx < w && gy < h {
                            if global_mask.get_pixel(gx, gy)[0] == 0 {
                                global_mask.put_pixel(gx, gy, image::Luma([255]));
                                allowed_mask_pixels += 1;
                            }
                        }
                    }
                }
            }

            if surface.safe_for_flat_fill {
                let mut changed = if surface.kind == SurfaceKind::GradientBubble || surface.is_enclosed {
                    apply_rowwise_gradient_fill(&mut cleaned, source, work_box, &mask, surface.fill_rgb)
                } else {
                    apply_flat_fill_masked(&mut cleaned, work_box, &mask, surface.fill_rgb)
                };
                // Post-clean Ghost Remnant QC: verify zero leftover dark/light glyph fragments
                // remain inside the eroded enclosed bubble interior; auto-clean if detected.
                if is_enclosed_flat {
                    let (ghost_mask, ghost_pixels) = detect_enclosed_bubble_ghost_mask(
                        &cleaned,
                        work_box,
                        group.bbox,
                        surface,
                        &sibling_bboxes,
                    );
                    if ghost_pixels > 0 {
                        warn!(
                            group = %group.id,
                            ghost_pixels,
                            "Post-clean QC detected residual ghost ink inside enclosed bubble; auto-cleaning"
                        );
                        for ly in 0..mh {
                            for lx in 0..mw {
                                if ghost_mask[ly * mw + lx] > 0 {
                                    let gx = work_box.x as u32 + lx as u32;
                                    let gy = work_box.y as u32 + ly as u32;
                                    if gx < w && gy < h && global_mask.get_pixel(gx, gy)[0] == 0 {
                                        global_mask.put_pixel(gx, gy, image::Luma([255]));
                                        allowed_mask_pixels += 1;
                                    }
                                }
                            }
                        }
                        let ghost_source = cleaned.clone();
                        changed += apply_rowwise_gradient_fill(
                            &mut cleaned,
                            &ghost_source,
                            work_box,
                            &ghost_mask,
                            surface.fill_rgb,
                        );
                    }
                }
                total_changed += changed;
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "CLEANED".to_string(),
                    method: if surface.is_dark {
                        "dark_bubble_fill".to_string()
                    } else if surface.kind == SurfaceKind::GradientBubble {
                        "rowwise_gradient_fill".to_string()
                    } else {
                        "flat_glyph_fill".to_string()
                    },
                    reason: None,
                    changed_pixels: changed,
                    bbox: group.bbox,
                });
                continue;
            }

            // Artwork inpainting safety gate (matches xianscan_sidecar.py):
            // check mask ratio against the WHOLE PAGE (<= 18%), NOT the tight text box
            // where dilated letters naturally fill 50-85% of their own bounding box!
            let page_mask_ratio = mask_count as f64 / ((w as f64) * (h as f64)).max(1.0);
            if self.cfg.strict_artwork_inpaint && page_mask_ratio > 0.18 {
                results.push(RemovalGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    method: "preserved".to_string(),
                    reason: Some("REMOVAL_NOT_SAFE".to_string()),
                    changed_pixels: 0,
                    bbox: group.bbox,
                });
                continue;
            }

            // Try in-process neural ONNX inpainting (MI-GAN fast CPU or LaMa) with generous
            // 56px surrounding artwork context; fall back to harmonic diffusion if absent.
            let patch_box = work_box.expand(56, 56, w, h);
            let mut patch_mask = vec![0u8; (patch_box.width * patch_box.height) as usize];
            for ly in 0..mh {
                for lx in 0..mw {
                    if mask[ly * mw + lx] > 0 {
                        let px = (work_box.x - patch_box.x) as usize + lx;
                        let py = (work_box.y - patch_box.y) as usize + ly;
                        patch_mask[py * (patch_box.width as usize) + px] = 255;
                    }
                }
            }

            match self.inpaint_patch_best(source, patch_box, &patch_mask) {
                Ok((inpainted_patch, method_name)) => {
                    inpaint_batches += 1;
                    let changed = composite_exact_mask(
                        &mut cleaned,
                        patch_box,
                        &inpainted_patch,
                        &patch_mask,
                    );
                    total_changed += changed;
                    results.push(RemovalGroupReport {
                        id: group.id.clone(),
                        status: "CLEANED".to_string(),
                        method: method_name.to_string(),
                        reason: None,
                        changed_pixels: changed,
                        bbox: group.bbox,
                    });
                }
                Err(err) => {
                    warn!(group = %group.id, error = %err, "Neural ONNX inpainting unavailable; using deterministic ring diffusion");
                    let diff_patch = inpaint_patch_diffusion(source, patch_box, &patch_mask);
                    let changed =
                        composite_exact_mask(&mut cleaned, patch_box, &diff_patch, &patch_mask);
                    total_changed += changed;
                    results.push(RemovalGroupReport {
                        id: group.id.clone(),
                        status: "CLEANED".to_string(),
                        method: "diffusion_fallback".to_string(),
                        reason: None,
                        changed_pixels: changed,
                        bbox: group.bbox,
                    });
                }
            }
        }

        // Exact-mask invariant audit: verify 0 pixels changed outside `global_mask`
        let mut outside_changed = 0usize;
        let src_raw = source.as_raw();
        let cln_raw = cleaned.as_raw();
        let msk_raw = global_mask.as_raw();
        for i in 0..(w as usize * h as usize) {
            if msk_raw[i] == 0 {
                let p = i * 3;
                if src_raw[p] != cln_raw[p]
                    || src_raw[p + 1] != cln_raw[p + 1]
                    || src_raw[p + 2] != cln_raw[p + 2]
                {
                    outside_changed += 1;
                }
            }
        }

        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        let report = RemovalReport {
            input_dimensions: [w, h],
            output_dimensions: [cleaned.width(), cleaned.height()],
            seconds,
            changed_pixels: total_changed,
            allowed_mask_pixels,
            outside_mask_changed_pixels: outside_changed,
            lama_batches: inpaint_batches,
            mode: self.active_inpaint_mode_label().to_string(),
            results,
        };
        Ok((cleaned, global_mask, report))
    }

    /// Run preferred neural ONNX inpainting (MI-GAN or LaMa) over `target_rect` using surrounding
    /// context strictly clamped inside `context_bounds`.
    /// Prevents white gutter pixels below a panel border from bleeding upward into dark panel artwork.
    pub fn inpaint_rect_within_bounds(
        &self,
        img: &mut RgbImage,
        target_rect: BBox,
        context_bounds: BBox,
    ) -> Result<bool> {
        let (w, h) = img.dimensions();
        if w < 8 || h < 8 {
            return Ok(false);
        }
        let bounds = context_bounds.clamp(w, h);
        let t = target_rect.clamp(w, h);
        let ix1 = t.x.max(bounds.x);
        let iy1 = t.y.max(bounds.y);
        let ix2 = t.right().min(bounds.right());
        let iy2 = t.bottom().min(bounds.bottom());
        if ix2 - ix1 < 4 || iy2 - iy1 < 4 {
            return Ok(false);
        }
        let clamped_target = BBox::new(ix1, iy1, ix2 - ix1, iy2 - iy1);

        if !self.any_neural_inpaint_present() {
            return Ok(false);
        }

        // Expand up to 64px for context, clamped strictly inside `bounds`.
        let px1 = (clamped_target.x - 64).max(bounds.x);
        let py1 = (clamped_target.y - 64).max(bounds.y);
        let px2 = (clamped_target.right() + 64).min(bounds.right());
        let py2 = (clamped_target.bottom() + 64).min(bounds.bottom());
        if px2 - px1 < 8 || py2 - py1 < 8 {
            return Ok(false);
        }
        let patch_box = BBox::new(px1, py1, px2 - px1, py2 - py1);
        let pw = patch_box.width as usize;
        let ph = patch_box.height as usize;
        let mut patch_mask = vec![0u8; pw * ph];

        let tx1 = (clamped_target.x - patch_box.x) as usize;
        let ty1 = (clamped_target.y - patch_box.y) as usize;
        let tx2 = (clamped_target.right() - patch_box.x) as usize;
        let ty2 = (clamped_target.bottom() - patch_box.y) as usize;
        for ly in ty1..ty2.min(ph) {
            for lx in tx1..tx2.min(pw) {
                patch_mask[ly * pw + lx] = 255;
            }
        }

        match self.inpaint_patch_best(img, patch_box, &patch_mask) {
            Ok((inpainted_patch, _)) => {
                composite_exact_mask(img, patch_box, &inpainted_patch, &patch_mask);
                Ok(true)
            }
            Err(err) => {
                warn!(error = %err, "Neural bounded rect inpainting failed");
                Ok(false)
            }
        }
    }

    /// Clean an arbitrary rectangular region for the interactive Bubble Editor:
    /// - Uniform bubble interior (3px border ring std-dev <= 18.0): fast median flat fill
    /// - Complex artwork: preferred neural ONNX inpainting (MI-GAN or LaMa)
    /// - Fallback: harmonic diffusion
    pub fn clean_rect_for_editor(
        &self,
        img: &mut RgbImage,
        target_rect: BBox,
    ) -> Result<String> {
        let (w, h) = img.dimensions();
        let t = target_rect.clamp(w, h);
        if t.width < 4 || t.height < 4 {
            return Ok("skipped".to_string());
        }

        // Sample 3px border ring strictly outside `t`.
        let rx1 = (t.x - 3).max(0) as u32;
        let ry1 = (t.y - 3).max(0) as u32;
        let rx2 = (t.right() + 3).min(w as i32) as u32;
        let ry2 = (t.bottom() + 3).min(h as i32) as u32;
        let mut rs = Vec::new();
        let mut gs = Vec::new();
        let mut bs = Vec::new();
        for y in ry1..ry2 {
            for x in rx1..rx2 {
                let inside = x >= t.x as u32
                    && x < t.right() as u32
                    && y >= t.y as u32
                    && y < t.bottom() as u32;
                if inside {
                    continue;
                }
                let p = img.get_pixel(x, y);
                rs.push(p[0]);
                gs.push(p[1]);
                bs.push(p[2]);
            }
        }

        if rs.len() >= 16 {
            let max_std = channel_std(&rs)
                .max(channel_std(&gs))
                .max(channel_std(&bs));
            if max_std <= 18.0 {
                let fill = Rgb([median_u8(&mut rs), median_u8(&mut gs), median_u8(&mut bs)]);
                for y in (t.y as u32)..(t.bottom() as u32) {
                    for x in (t.x as u32)..(t.right() as u32) {
                        img.put_pixel(x, y, fill);
                    }
                }
                return Ok("flat_fill".to_string());
            }
        }

        let full_bounds = BBox::new(0, 0, w as i32, h as i32);
        if self.inpaint_rect_within_bounds(img, t, full_bounds)? {
            let label = match self.preferred_backend() {
                InpaintBackend::Lama if self.lama_model_present() => "lama_onnx",
                _ if self.migan_model_present() => "migan_onnx",
                _ => "lama_onnx",
            };
            return Ok(label.to_string());
        }

        let patch_box = t.expand(32, 32, w, h);
        let pw = patch_box.width as usize;
        let ph = patch_box.height as usize;
        let mut patch_mask = vec![0u8; pw * ph];
        let tx1 = (t.x - patch_box.x) as usize;
        let ty1 = (t.y - patch_box.y) as usize;
        let tx2 = (t.right() - patch_box.x) as usize;
        let ty2 = (t.bottom() - patch_box.y) as usize;
        for ly in ty1..ty2.min(ph) {
            for lx in tx1..tx2.min(pw) {
                patch_mask[ly * pw + lx] = 255;
            }
        }
        let diff_patch = inpaint_patch_diffusion(img, patch_box, &patch_mask);
        composite_exact_mask(img, patch_box, &diff_patch, &patch_mask);
        Ok("diffusion".to_string())
    }

    /// Dispatch patch inpainting according to `preferred_backend` (`Auto` / `Migan` / `Lama`),
    /// returning `(inpainted_patch, method_label)`.
    fn inpaint_patch_best(
        &self,
        source: &RgbImage,
        patch_box: BBox,
        patch_mask: &[u8],
    ) -> Result<(RgbImage, &'static str)> {
        let prefer_lama = self.preferred_backend() == InpaintBackend::Lama;
        if prefer_lama {
            if self.lama_model_present() {
                match self.inpaint_patch_lama(source, patch_box, patch_mask) {
                    Ok(out) => return Ok((out, "lama_onnx")),
                    Err(err) => {
                        warn!(error = %err, "LaMa ONNX inference failed; trying MI-GAN fallback");
                    }
                }
            }
            if self.migan_model_present() {
                return self
                    .inpaint_patch_migan(source, patch_box, patch_mask)
                    .map(|out| (out, "migan_onnx"));
            }
        } else {
            if self.migan_model_present() {
                match self.inpaint_patch_migan(source, patch_box, patch_mask) {
                    Ok(out) => return Ok((out, "migan_onnx")),
                    Err(err) => {
                        warn!(error = %err, "MI-GAN ONNX inference failed; trying LaMa fallback");
                    }
                }
            }
            if self.lama_model_present() {
                return self
                    .inpaint_patch_lama(source, patch_box, patch_mask)
                    .map(|out| (out, "lama_onnx"));
            }
        }
        Err(anyhow!("no neural ONNX inpaint model available"))
    }

    /// Run `migan_pipeline_v2.onnx` (Picsart MI-GAN 512, ~27 MB, uint8 I/O) on a single patch.
    /// Contract:
    /// - Input `image`: `uint8 [1, 3, H, W]` RGB (0..255)
    /// - Input `mask`:  `uint8 [1, 1, H, W]` where `255 = keep`, `0 = fill` (inverse of LaMa!)
    /// - Output `result`: `uint8 [1, 3, H, W]` RGB (0..255)
    fn inpaint_patch_migan(
        &self,
        source: &RgbImage,
        patch_box: BBox,
        patch_mask: &[u8],
    ) -> Result<RgbImage> {
        let model_path = self
            .cfg
            .migan_model_path
            .as_ref()
            .filter(|p| p.is_file())
            .ok_or_else(|| anyhow!("MI-GAN ONNX model missing"))?;

        // Free heavy LaMa session if switching to MI-GAN to keep VPS RAM minimal.
        *self.lama.lock() = None;

        let mut guard = self.migan.lock();
        if guard.is_none() {
            info!(
                model = %model_path.display(),
                threads = self.cfg.intra_threads,
                "Loading MI-GAN ONNX session in-process"
            );
            let env = comic_core::shared_ort_env()?;
            let session = Session::builder(&env)
                .map_err(|e| anyhow!("{e}"))?
                .with_optimization_level(GraphOptimizationLevel::Level1)
                .map_err(|e| anyhow!("{e}"))?
                .with_memory_pattern(false)
                .map_err(|e| anyhow!("{e}"))?
                .with_intra_threads(self.cfg.intra_threads)
                .map_err(|e| anyhow!("{e}"))?
                .commit_from_file(model_path)
                .map_err(|e| anyhow!("failed to load MI-GAN ONNX {}: {e}", model_path.display()))?;
            *guard = Some(LoadedSession {
                session,
                last_used: Instant::now(),
            });
        }
        let loaded = guard.as_mut().unwrap();
        loaded.last_used = Instant::now();

        let pw = patch_box.width as u32;
        let ph = patch_box.height as u32;
        let crop =
            imageops::crop_imm(source, patch_box.x as u32, patch_box.y as u32, pw, ph).to_image();

        let max_side = pw.max(ph).max(1);
        let scale = if max_side > self.cfg.max_migan_patch_side {
            self.cfg.max_migan_patch_side as f32 / max_side as f32
        } else {
            1.0
        };
        let work_w = ((pw as f32 * scale).round() as u32).max(16);
        let work_h = ((ph as f32 * scale).round() as u32).max(16);

        let resized_img = if work_w == pw && work_h == ph {
            crop.clone()
        } else {
            imageops::resize(&crop, work_w, work_h, FilterType::Triangle)
        };
        let mask_img = image::GrayImage::from_raw(pw, ph, patch_mask.to_vec())
            .ok_or_else(|| anyhow!("invalid patch mask dims"))?;
        let resized_mask = if work_w == pw && work_h == ph {
            mask_img
        } else {
            imageops::resize(&mask_img, work_w, work_h, FilterType::Nearest)
        };

        let hw = (work_w as usize) * (work_h as usize);
        let mut img_tensor = vec![0u8; 3 * hw];
        let mut msk_tensor = vec![255u8; hw];
        let mut hole_pixels = 0usize;

        let raw = resized_img.as_raw();
        let mraw = resized_mask.as_raw();
        for i in 0..hw {
            img_tensor[i] = raw[i * 3];
            img_tensor[hw + i] = raw[i * 3 + 1];
            img_tensor[2 * hw + i] = raw[i * 3 + 2];
            if mraw[i] > 0 {
                msk_tensor[i] = 0; // 0 = fill hole in MI-GAN v2
                hole_pixels += 1;
            }
        }
        if hole_pixels == 0 {
            return Ok(crop);
        }

        let t_img = Tensor::from_array(([1usize, 3, work_h as usize, work_w as usize], img_tensor))?;
        let t_msk = Tensor::from_array(([1usize, 1, work_h as usize, work_w as usize], msk_tensor))?;

        let input_names: Vec<String> = loaded
            .session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let img_name = input_names
            .first()
            .cloned()
            .unwrap_or_else(|| "image".to_string());
        let msk_name = input_names
            .get(1)
            .cloned()
            .unwrap_or_else(|| "mask".to_string());

        let outputs = loaded
            .session
            .run(vec![(img_name, t_img), (msk_name, t_msk)])?;
        let (_, first_val) = outputs
            .iter()
            .next()
            .ok_or_else(|| anyhow!("MI-GAN ONNX returned no output"))?;
        let (shape, data) = first_val.try_extract_tensor::<u8>()?;
        if shape.len() != 4 {
            return Err(anyhow!("unexpected MI-GAN output rank: {:?}", shape));
        }
        let oh = shape[2] as usize;
        let ow = shape[3] as usize;
        let ohw = oh * ow;

        let mut out_work = RgbImage::new(work_w, work_h);
        for y in 0..work_h {
            for x in 0..work_w {
                let idx = (y as usize) * ow + (x as usize);
                if idx + 2 * ohw < data.len() {
                    out_work.put_pixel(
                        x,
                        y,
                        Rgb([data[idx], data[ohw + idx], data[2 * ohw + idx]]),
                    );
                }
            }
        }

        if work_w == pw && work_h == ph {
            Ok(out_work)
        } else {
            Ok(imageops::resize(&out_work, pw, ph, FilterType::Triangle))
        }
    }

    /// Run `lama.onnx` (dynamic spatial dims, multiple of 8) on a single artwork patch.
    fn inpaint_patch_lama(
        &self,
        source: &RgbImage,
        patch_box: BBox,
        patch_mask: &[u8],
    ) -> Result<RgbImage> {
        let mut guard = self.lama.lock();
        if guard.is_none() {
            info!(
                model = %self.cfg.lama_model_path.display(),
                threads = self.cfg.intra_threads,
                "Loading LaMa ONNX session in-process"
            );
            let env = comic_core::shared_ort_env()?;
            let session = Session::builder(&env)
                .map_err(|e| anyhow!("{e}"))?
                .with_optimization_level(GraphOptimizationLevel::Level1)
                .map_err(|e| anyhow!("{e}"))?
                .with_memory_pattern(false)
                .map_err(|e| anyhow!("{e}"))?
                .with_intra_threads(self.cfg.intra_threads)
                .map_err(|e| anyhow!("{e}"))?
                .commit_from_file(&self.cfg.lama_model_path)
                .map_err(|e| {
                    anyhow!(
                        "failed to load LaMa ONNX {}: {e}",
                        self.cfg.lama_model_path.display()
                    )
                })?;
            *guard = Some(LoadedSession {
                session,
                last_used: Instant::now(),
            });
        }
        let loaded = guard.as_mut().unwrap();
        loaded.last_used = Instant::now();

        let pw = patch_box.width as u32;
        let ph = patch_box.height as u32;
        let crop =
            imageops::crop_imm(source, patch_box.x as u32, patch_box.y as u32, pw, ph).to_image();

        // Downscale if larger than max_lama_patch_side, pad to multiple of 8
        let max_side = pw.max(ph).max(1);
        let scale = if max_side > self.cfg.max_lama_patch_side {
            self.cfg.max_lama_patch_side as f32 / max_side as f32
        } else {
            1.0
        };
        let work_w = ((pw as f32 * scale).round() as u32).max(8);
        let work_h = ((ph as f32 * scale).round() as u32).max(8);
        let pad_w = ((work_w + 7) / 8) * 8;
        let pad_h = ((work_h + 7) / 8) * 8;

        let resized_img = if work_w == pw && work_h == ph {
            crop
        } else {
            imageops::resize(&crop, work_w, work_h, FilterType::Triangle)
        };
        let mask_img = image::GrayImage::from_raw(pw, ph, patch_mask.to_vec())
            .ok_or_else(|| anyhow!("invalid patch mask dims"))?;
        let resized_mask = if work_w == pw && work_h == ph {
            mask_img
        } else {
            imageops::resize(&mask_img, work_w, work_h, FilterType::Nearest)
        };

        // Prepare NCHW image [1, 3, pad_h, pad_w] in 0..1 and mask [1, 1, pad_h, pad_w] in {0, 1}
        let hw = (pad_w as usize) * (pad_h as usize);
        let mut img_tensor = vec![0.0f32; 3 * hw];
        let mut msk_tensor = vec![0.0f32; hw];

        for y in 0..pad_h {
            let sy = y.min(work_h - 1);
            for x in 0..pad_w {
                let sx = x.min(work_w - 1);
                let idx = (y as usize) * (pad_w as usize) + (x as usize);
                if resized_mask.get_pixel(sx, sy)[0] > 0 {
                    msk_tensor[idx] = 1.0;
                } else {
                    let p = resized_img.get_pixel(sx, sy);
                    img_tensor[idx] = p[0] as f32 / 255.0;
                    img_tensor[hw + idx] = p[1] as f32 / 255.0;
                    img_tensor[2 * hw + idx] = p[2] as f32 / 255.0;
                }
            }
        }

        let t_img = Tensor::from_array(([1usize, 3, pad_h as usize, pad_w as usize], img_tensor))?;
        let t_msk = Tensor::from_array(([1usize, 1, pad_h as usize, pad_w as usize], msk_tensor))?;

        let input_names: Vec<String> = loaded
            .session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let img_name = input_names
            .first()
            .cloned()
            .unwrap_or_else(|| "image".to_string());
        let msk_name = input_names
            .get(1)
            .cloned()
            .unwrap_or_else(|| "mask".to_string());

        let outputs = loaded
            .session
            .run(vec![(img_name, t_img), (msk_name, t_msk)])?;
        let (_, first_val) = outputs
            .iter()
            .next()
            .ok_or_else(|| anyhow!("LaMa ONNX returned no output"))?;
        let (shape, data) = first_val.try_extract_tensor::<f32>()?;
        if shape.len() != 4 {
            return Err(anyhow!("unexpected LaMa output rank: {:?}", shape));
        }
        let oh = shape[2] as usize;
        let ow = shape[3] as usize;
        let ohw = oh * ow;

        // Detect whether model outputs 0..1 or 0..255
        let max_v = data.iter().take(4096).copied().fold(0.0f32, f32::max);
        let mult = if max_v <= 2.0 { 255.0 } else { 1.0 };

        let mut out_work = RgbImage::new(work_w, work_h);
        for y in 0..work_h {
            for x in 0..work_w {
                let idx = (y as usize) * ow + (x as usize);
                if idx + 2 * ohw < data.len() {
                    let r = (data[idx] * mult).round().clamp(0.0, 255.0) as u8;
                    let g = (data[ohw + idx] * mult).round().clamp(0.0, 255.0) as u8;
                    let b = (data[2 * ohw + idx] * mult).round().clamp(0.0, 255.0) as u8;
                    out_work.put_pixel(x, y, Rgb([r, g, b]));
                }
            }
        }

        if work_w == pw && work_h == ph {
            Ok(out_work)
        } else {
            Ok(imageops::resize(&out_work, pw, ph, FilterType::Triangle))
        }
    }
}

fn apply_rowwise_gradient_fill(
    target: &mut RgbImage,
    source: &RgbImage,
    work_box: BBox,
    mask: &[u8],
    fallback: [u8; 3],
) -> usize {
    let w = work_box.width as usize;
    let h = work_box.height as usize;
    let mut changed = 0usize;

    for ly in 0..h {
        let gy = work_box.y as u32 + ly as u32;
        if gy >= target.height() {
            continue;
        }
        // Sample clean unmasked pixels on this row to capture vertical/horizontal gradient seamlessly
        let mut row_rs = Vec::new();
        let mut row_gs = Vec::new();
        let mut row_bs = Vec::new();
        for lx in 0..w {
            if mask[ly * w + lx] == 0 {
                let gx = work_box.x as u32 + lx as u32;
                if gx < source.width() {
                    let p = source.get_pixel(gx, gy);
                    row_rs.push(p[0]);
                    row_gs.push(p[1]);
                    row_bs.push(p[2]);
                }
            }
        }
        let row_fill = if row_rs.len() >= 4 {
            row_rs.sort_unstable();
            row_gs.sort_unstable();
            row_bs.sort_unstable();
            let mid = row_rs.len() / 2;
            [row_rs[mid], row_gs[mid], row_bs[mid]]
        } else {
            fallback
        };

        let mut lx = 0usize;
        while lx < w {
            if mask[ly * w + lx] == 0 {
                lx += 1;
                continue;
            }
            let run_start = lx;
            while lx < w && mask[ly * w + lx] > 0 {
                lx += 1;
            }
            let run_end = lx; // exclusive

            // Interpolate smoothly between left clean pixel and right clean pixel when both exist
            let left_px = if run_start > 0 {
                let gx = work_box.x as u32 + (run_start - 1) as u32;
                if gx < source.width() {
                    let p = source.get_pixel(gx, gy);
                    Some([p[0], p[1], p[2]])
                } else {
                    None
                }
            } else {
                None
            };
            let right_px = if run_end < w {
                let gx = work_box.x as u32 + run_end as u32;
                if gx < source.width() {
                    let p = source.get_pixel(gx, gy);
                    Some([p[0], p[1], p[2]])
                } else {
                    None
                }
            } else {
                None
            };

            let span = (run_end - run_start).max(1) as f32;
            for x in run_start..run_end {
                let gx = work_box.x as u32 + x as u32;
                if gx >= target.width() {
                    continue;
                }
                let rgb = match (left_px, right_px) {
                    (Some(l), Some(r)) => {
                        let t = (x - run_start + 1) as f32 / (span + 1.0);
                        [
                            ((l[0] as f32 * (1.0 - t) + r[0] as f32 * t).round() as u8)
                                .saturating_add(0),
                            (l[1] as f32 * (1.0 - t) + r[1] as f32 * t).round() as u8,
                            (l[2] as f32 * (1.0 - t) + r[2] as f32 * t).round() as u8,
                        ]
                    }
                    _ => row_fill,
                };
                let fill_px = Rgb(rgb);
                if *target.get_pixel(gx, gy) != fill_px {
                    target.put_pixel(gx, gy, fill_px);
                    changed += 1;
                }
            }
        }
    }
    changed
}

fn apply_flat_fill_masked(
    target: &mut RgbImage,
    work_box: BBox,
    mask: &[u8],
    fill: [u8; 3],
) -> usize {
    let w = work_box.width as usize;
    let h = work_box.height as usize;
    let mut changed = 0usize;
    let fill_px = Rgb(fill);

    for ly in 0..h {
        let gy = work_box.y as u32 + ly as u32;
        if gy >= target.height() {
            continue;
        }
        for lx in 0..w {
            if mask[ly * w + lx] > 0 {
                let gx = work_box.x as u32 + lx as u32;
                if gx < target.width() {
                    let cur = *target.get_pixel(gx, gy);
                    if cur != fill_px {
                        target.put_pixel(gx, gy, fill_px);
                        changed += 1;
                    }
                }
            }
        }
    }
    changed
}

/// Composite `inpainted_patch` onto `target` strictly through `patch_mask > 0`.
fn composite_exact_mask(
    target: &mut RgbImage,
    patch_box: BBox,
    inpainted_patch: &RgbImage,
    patch_mask: &[u8],
) -> usize {
    let pw = patch_box.width as usize;
    let ph = patch_box.height as usize;
    let mut changed = 0usize;
    for ly in 0..ph {
        let gy = patch_box.y as u32 + ly as u32;
        if gy >= target.height() {
            continue;
        }
        for lx in 0..pw {
            if patch_mask[ly * pw + lx] > 0 {
                let gx = patch_box.x as u32 + lx as u32;
                if gx < target.width() {
                    let new_px = *inpainted_patch.get_pixel(lx as u32, ly as u32);
                    if *target.get_pixel(gx, gy) != new_px {
                        target.put_pixel(gx, gy, new_px);
                        changed += 1;
                    }
                }
            }
        }
    }
    changed
}

/// Fast harmonic/Laplace diffusion inpainting fallback when `lama.onnx` is absent.
fn inpaint_patch_diffusion(source: &RgbImage, patch_box: BBox, patch_mask: &[u8]) -> RgbImage {
    let pw = patch_box.width as usize;
    let ph = patch_box.height as usize;
    let mut buf = vec![[0.0f32; 3]; pw * ph];

    // Seed with surrounding non-mask pixels
    let mut sum_bg = [0.0f64; 3];
    let mut cnt_bg = 0usize;
    for ly in 0..ph {
        for lx in 0..pw {
            let p = source.get_pixel(patch_box.x as u32 + lx as u32, patch_box.y as u32 + ly as u32);
            let idx = ly * pw + lx;
            if patch_mask[idx] == 0 {
                buf[idx] = [p[0] as f32, p[1] as f32, p[2] as f32];
                sum_bg[0] += p[0] as f64;
                sum_bg[1] += p[1] as f64;
                sum_bg[2] += p[2] as f64;
                cnt_bg += 1;
            }
        }
    }
    let avg = if cnt_bg > 0 {
        [
            (sum_bg[0] / cnt_bg as f64) as f32,
            (sum_bg[1] / cnt_bg as f64) as f32,
            (sum_bg[2] / cnt_bg as f64) as f32,
        ]
    } else {
        [255.0, 255.0, 255.0]
    };
    for i in 0..(pw * ph) {
        if patch_mask[i] > 0 {
            buf[i] = avg;
        }
    }

    // 24 iterations of Gauss-Seidel harmonic diffusion strictly inside mask
    for _ in 0..24 {
        for ly in 1..ph.saturating_sub(1) {
            for lx in 1..pw.saturating_sub(1) {
                let idx = ly * pw + lx;
                if patch_mask[idx] == 0 {
                    continue;
                }
                let up = buf[idx - pw];
                let dn = buf[idx + pw];
                let lt = buf[idx - 1];
                let rt = buf[idx + 1];
                buf[idx] = [
                    0.25 * (up[0] + dn[0] + lt[0] + rt[0]),
                    0.25 * (up[1] + dn[1] + lt[1] + rt[1]),
                    0.25 * (up[2] + dn[2] + lt[2] + rt[2]),
                ];
            }
        }
    }

    let mut out = RgbImage::new(pw as u32, ph as u32);
    for ly in 0..ph {
        for lx in 0..pw {
            let v = buf[ly * pw + lx];
            out.put_pixel(
                lx as u32,
                ly as u32,
                Rgb([
                    v[0].round().clamp(0.0, 255.0) as u8,
                    v[1].round().clamp(0.0, 255.0) as u8,
                    v[2].round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    out
}

fn channel_std(values: &[u8]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let n = values.len() as f32;
    let mean = values.iter().map(|&v| v as f32).sum::<f32>() / n;
    let var = values
        .iter()
        .map(|&v| {
            let d = v as f32 - mean;
            d * d
        })
        .sum::<f32>()
        / n;
    var.sqrt()
}

fn median_u8(values: &mut [u8]) -> u8 {
    if values.is_empty() {
        return 255;
    }
    let mid = values.len() / 2;
    values.select_nth_unstable(mid);
    values[mid]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::analyze_surfaces;

    #[test]
    fn clean_page_never_modifies_outside_glyph_mask() {
        let mut img = RgbImage::from_pixel(240, 240, Rgb([90, 120, 150]));
        for y in 40..200 {
            for x in 40..200 {
                let border = x <= 42 || x >= 197 || y <= 42 || y >= 197;
                img.put_pixel(x, y, if border { Rgb([0, 0, 0]) } else { Rgb([252, 252, 252]) });
            }
        }
        // Realistic letter-shaped dark blocks (12x22 each) inside the speech bubble
        for gx in [84u32, 102, 120, 138] {
            for y in 108..130 {
                for x in gx..(gx + 12) {
                    if x < gx + 3 || y < 112 || y > 125 {
                        img.put_pixel(x, y, Rgb([20, 20, 20]));
                    }
                }
            }
        }
        let group = DialogueGroup {
            id: "bubble-001".into(),
            text: "TEST".into(),
            translation: "UJI".into(),
            bbox: BBox::new(78, 103, 84, 34),
            region_ids: vec!["ocr-1".into()],
            region_bboxes: vec![BBox::new(78, 103, 84, 34)],
            confidence: 0.99,
            is_promo: false,
            is_sfx: false,
        };
        let smap = analyze_surfaces(&img, &[group.clone()]);
        let engine = CleanEngine::new(CleanEngineConfig::default());
        let (cleaned, _mask, report) = engine.clean_page(&img, &[group], &smap).unwrap();
        assert_eq!(report.outside_mask_changed_pixels, 0);
        assert!(report.changed_pixels > 100);
        // Bubble outline must remain intact
        assert_eq!(*cleaned.get_pixel(41, 120), Rgb([0, 0, 0]));
    }

    #[test]
    fn clean_page_preserves_identical_and_ocr_misread_names_and_erases_clipped_ghosts() {
        let mut img = RgbImage::from_pixel(260, 260, Rgb([255, 255, 255]));
        // Draw black enclosed bubble border (30..230, 30..230)
        for y in 30..230u32 {
            for x in 30..230u32 {
                let border = x <= 32 || x >= 227 || y <= 32 || y >= 227;
                if border {
                    img.put_pixel(x, y, Rgb([0, 0, 0]));
                }
            }
        }
        // Draw tall stylized letters extending y=52..180, while OCR box clips top at y=84..180
        for gx in [75u32, 105, 135, 165] {
            for y in 52..180u32 {
                for x in gx..(gx + 14) {
                    img.put_pixel(x, y, Rgb([12, 12, 12]));
                }
            }
        }

        // Case 1: Identical / 1-char OCR misread Latin name ("TAEWOO!" -> "Jae-woo!") MUST be preserved 100%
        let name_group = DialogueGroup {
            id: "bubble-name".into(),
            text: "TAEWOO!".into(),
            translation: "Jae-woo!".into(),
            bbox: BBox::new(70, 84, 118, 98),
            region_ids: vec!["ocr-1".into()],
            region_bboxes: vec![BBox::new(70, 84, 118, 98)],
            confidence: 0.95,
            is_promo: false,
            is_sfx: false,
        };
        let smap_name = analyze_surfaces(&img, &[name_group.clone()]);
        let engine = CleanEngine::new(CleanEngineConfig::default());
        let (cleaned_name, _, report_name) =
            engine.clean_page(&img, &[name_group], &smap_name).unwrap();
        assert_eq!(report_name.changed_pixels, 0);
        assert_eq!(report_name.results[0].status, "PRESERVED");
        assert_eq!(*cleaned_name.get_pixel(80, 120), Rgb([12, 12, 12]));

        // Case 2: Genuine translation ("WATCH OUT!" -> "AWAS!") with clipped OCR top MUST clean 100% of ascenders
        let real_group = DialogueGroup {
            id: "bubble-shout".into(),
            text: "WATCH OUT!".into(),
            translation: "AWAS!".into(),
            bbox: BBox::new(70, 84, 118, 98),
            region_ids: vec!["ocr-1".into()],
            region_bboxes: vec![BBox::new(70, 84, 118, 98)],
            confidence: 0.95,
            is_promo: false,
            is_sfx: false,
        };
        let smap_real = analyze_surfaces(&img, &[real_group.clone()]);
        let (cleaned_real, _, report_real) =
            engine.clean_page(&img, &[real_group], &smap_real).unwrap();
        assert_eq!(report_real.outside_mask_changed_pixels, 0);
        assert_eq!(report_real.results[0].status, "CLEANED");
        // Verify ZERO dark ghost pixels remain at the clipped top ascenders (y=52..83)!
        let mut leftover_dark = 0usize;
        for y in 40..220u32 {
            for x in 40..220u32 {
                let p = cleaned_real.get_pixel(x, y);
                if p[0] < 200 || p[1] < 200 || p[2] < 200 {
                    leftover_dark += 1;
                }
            }
        }
        assert_eq!(leftover_dark, 0, "clipped ascender tips must leave 0 ghost pixels");
        // Bubble outline must stay 100% crisp black
        assert_eq!(*cleaned_real.get_pixel(31, 120), Rgb([0, 0, 0]));
    }
}
