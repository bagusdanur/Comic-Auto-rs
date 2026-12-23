use comic_core::BBox;
use image::{DynamicImage, GenericImageView, RgbImage, imageops::{self, FilterType}};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateMatchKind {
    /// Monochrome silhouette of a red scanlator emblem (e.g. `vortex-red-template.png`)
    /// matched against the page's red-dominance channel `max(0, R - max(G, B))`.
    RedSilhouette,
    /// Full RGB/RGBA cropped logo patch (e.g. `assets/branding/templates/*.png`)
    /// matched via masked ZNCC + RGB MAE color verification.
    ColorPatch,
}

#[derive(Debug, Clone)]
struct GrayTemplate {
    w: u32,
    h: u32,
    /// Normalized template values (zero-mean) over active mask pixels
    vals: Vec<f32>,
    /// Active pixel mask (1 = active, 0 = transparent/ignored)
    mask: Vec<u8>,
    /// L2 norm of zero-mean `vals` over active pixels
    norm: f32,
    active_count: usize,
    /// Optional reference RGB pixels (length w*h) for `ColorPatch` MAE check
    rgb: Vec<[u8; 3]>,
    /// For `RedSilhouette`: active foreground pixels (val > 0.5) count
    fg_mask: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct VisualLogoTemplate {
    pub name: String,
    pub kind: TemplateMatchKind,
    pub base_w: u32,
    pub base_h: u32,
    /// Coarse downscaled (`1/4`x) templates for each supported scale
    coarse_scales: Vec<(f32, GrayTemplate)>,
    /// Full-resolution templates for fine refinement at each supported scale
    fine_scales: Vec<(f32, GrayTemplate)>,
}

#[derive(Debug, Clone)]
pub struct VisualLogoMatch {
    pub template_name: String,
    pub kind: TemplateMatchKind,
    pub bbox: BBox,
    pub score: f32,
}

fn build_gray_template_from_luma(img: &image::GrayImage, is_silhouette: bool) -> Option<GrayTemplate> {
    let (w, h) = img.dimensions();
    if w < 6 || h < 6 {
        return None;
    }
    let n = (w * h) as usize;
    let mut raw = Vec::with_capacity(n);
    let mut fg_mask = Vec::with_capacity(n);
    let mut sum = 0.0f64;
    for p in img.pixels() {
        let v = p[0] as f32;
        raw.push(v);
        fg_mask.push(if is_silhouette && p[0] >= 128 { 1 } else { 0 });
        sum += v as f64;
    }
    let mean = (sum / n as f64) as f32;
    let mut sq = 0.0f64;
    let mut vals = Vec::with_capacity(n);
    for v in raw {
        let d = v - mean;
        vals.push(d);
        sq += (d as f64) * (d as f64);
    }
    let norm = sq.sqrt() as f32;
    if norm < 1e-3 {
        return None;
    }
    Some(GrayTemplate {
        w,
        h,
        vals,
        mask: vec![1; n],
        norm,
        active_count: n,
        rgb: Vec::new(),
        fg_mask,
    })
}

fn build_color_template_from_rgba(img: &image::RgbaImage) -> Option<GrayTemplate> {
    let (w, h) = img.dimensions();
    if w < 6 || h < 6 {
        return None;
    }
    let n = (w * h) as usize;
    let mut luma = Vec::with_capacity(n);
    let mut mask = Vec::with_capacity(n);
    let mut rgb = Vec::with_capacity(n);
    let mut sum = 0.0f64;
    let mut active = 0usize;
    for p in img.pixels() {
        let l = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
        luma.push(l);
        rgb.push([p[0], p[1], p[2]]);
        if p[3] >= 128 {
            mask.push(1);
            sum += l as f64;
            active += 1;
        } else {
            mask.push(0);
        }
    }
    if active < 24 {
        return None;
    }
    let mean = (sum / active as f64) as f32;
    let mut vals = vec![0.0f32; n];
    let mut sq = 0.0f64;
    for i in 0..n {
        if mask[i] > 0 {
            let d = luma[i] - mean;
            vals[i] = d;
            sq += (d as f64) * (d as f64);
        }
    }
    let norm = sq.sqrt() as f32;
    if norm < 1e-3 {
        return None;
    }
    Some(GrayTemplate {
        w,
        h,
        vals,
        mask,
        norm,
        active_count: active,
        rgb,
        fg_mask: Vec::new(),
    })
}

fn is_binary_silhouette(img: &DynamicImage) -> bool {
    let gray = img.to_luma8();
    let total = (gray.width() * gray.height()) as usize;
    if total == 0 {
        return false;
    }
    let extreme = gray
        .pixels()
        .filter(|p| p[0] <= 24 || p[0] >= 231)
        .count();
    let is_luma_mode = matches!(img, DynamicImage::ImageLuma8(_) | DynamicImage::ImageLumaA8(_));
    is_luma_mode && (extreme as f64 / total as f64) >= 0.82
}

impl VisualLogoTemplate {
    pub fn from_file(path: &Path) -> Option<Self> {
        let dyn_img = image::open(path).ok()?;
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "template".into());
        Self::from_image(name, &dyn_img)
    }

    pub fn from_image(name: String, dyn_img: &DynamicImage) -> Option<Self> {
        let (base_w, base_h) = dyn_img.dimensions();
        if base_w < 16 || base_h < 16 {
            return None;
        }
        let lc = name.to_ascii_lowercase();
        let kind = if lc.contains("red") || is_binary_silhouette(dyn_img) {
            TemplateMatchKind::RedSilhouette
        } else {
            TemplateMatchKind::ColorPatch
        };

        let scales: &[f32] = match kind {
            TemplateMatchKind::RedSilhouette => &[0.55, 0.72, 0.88, 1.0, 1.15],
            TemplateMatchKind::ColorPatch => &[0.85, 1.0, 1.15],
        };

        let mut coarse_scales = Vec::new();
        let mut fine_scales = Vec::new();
        for &sc in scales {
            let fw = ((base_w as f32 * sc).round() as u32).max(12);
            let fh = ((base_h as f32 * sc).round() as u32).max(12);
            let cw = (fw / 4).max(6);
            let ch = (fh / 4).max(6);
            match kind {
                TemplateMatchKind::RedSilhouette => {
                    let gray = dyn_img.to_luma8();
                    let fine_img = imageops::resize(&gray, fw, fh, FilterType::Triangle);
                    let coarse_img = imageops::resize(&gray, cw, ch, FilterType::Triangle);
                    if let (Some(ft), Some(ct)) = (
                        build_gray_template_from_luma(&fine_img, true),
                        build_gray_template_from_luma(&coarse_img, true),
                    ) {
                        fine_scales.push((sc, ft));
                        coarse_scales.push((sc, ct));
                    }
                }
                TemplateMatchKind::ColorPatch => {
                    let rgba = dyn_img.to_rgba8();
                    let fine_img = imageops::resize(&rgba, fw, fh, FilterType::Triangle);
                    let coarse_img = imageops::resize(&rgba, cw, ch, FilterType::Triangle);
                    if let (Some(ft), Some(ct)) = (
                        build_color_template_from_rgba(&fine_img),
                        build_color_template_from_rgba(&coarse_img),
                    ) {
                        fine_scales.push((sc, ft));
                        coarse_scales.push((sc, ct));
                    }
                }
            }
        }
        if fine_scales.is_empty() {
            return None;
        }
        Some(Self {
            name,
            kind,
            base_w,
            base_h,
            coarse_scales,
            fine_scales,
        })
    }
}

/// Load all visual logo templates from `branding_dir/*-template.png` and `branding_dir/templates/*.png`.
pub fn load_logo_templates(branding_dir: &Path) -> Vec<VisualLogoTemplate> {
    let mut paths = Vec::new();
    if let Ok(entries) = std::fs::read_dir(branding_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let lc = name.to_ascii_lowercase();
                    if lc.ends_with("-template.png") || lc.ends_with("_template.png") {
                        paths.push(p);
                    }
                }
            }
        }
    }
    let sub = branding_dir.join("templates");
    if let Ok(entries) = std::fs::read_dir(&sub) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
                    if matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp") {
                        paths.push(p);
                    }
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
        .iter()
        .filter_map(|p| VisualLogoTemplate::from_file(p))
        .collect()
}

fn build_red_dominance_plane(img: &RgbImage) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let mut plane = Vec::with_capacity((w * h) as usize);
    for p in img.pixels() {
        let r = p[0] as i32;
        let gb = (p[1].max(p[2])) as i32;
        plane.push((r - gb).clamp(0, 255) as u8);
    }
    plane
}

fn build_luma_plane(img: &RgbImage) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let mut plane = Vec::with_capacity((w * h) as usize);
    for p in img.pixels() {
        let l = (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32)
            .round()
            .clamp(0.0, 255.0) as u8;
        plane.push(l);
    }
    plane
}

fn downsample_4x(plane: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let cw = (w / 4).max(1);
    let ch = (h / 4).max(1);
    let mut out = vec![0u8; (cw * ch) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let mut sum = 0u32;
            let mut cnt = 0u32;
            for dy in 0..4 {
                let sy = cy * 4 + dy;
                if sy >= h {
                    continue;
                }
                let row_off = (sy * w) as usize;
                for dx in 0..4 {
                    let sx = cx * 4 + dx;
                    if sx < w {
                        sum += plane[row_off + sx as usize] as u32;
                        cnt += 1;
                    }
                }
            }
            out[(cy * cw + cx) as usize] = if cnt > 0 { (sum / cnt) as u8 } else { 0 };
        }
    }
    (out, cw, ch)
}

fn zncc_at(plane: &[u8], pw: u32, x0: u32, y0: u32, tpl: &GrayTemplate) -> f32 {
    let tw = tpl.w as usize;
    let th = tpl.h as usize;
    let stride = pw as usize;

    let mut sum = 0.0f64;
    for ty in 0..th {
        let row = (y0 as usize + ty) * stride + x0 as usize;
        let trow = ty * tw;
        for tx in 0..tw {
            if tpl.mask[trow + tx] > 0 {
                sum += plane[row + tx] as f64;
            }
        }
    }
    let mean = (sum / tpl.active_count as f64) as f32;
    let mut dot = 0.0f64;
    let mut sq = 0.0f64;
    for ty in 0..th {
        let row = (y0 as usize + ty) * stride + x0 as usize;
        let trow = ty * tw;
        for tx in 0..tw {
            let tidx = trow + tx;
            if tpl.mask[tidx] > 0 {
                let d = plane[row + tx] as f32 - mean;
                dot += (d * tpl.vals[tidx]) as f64;
                sq += (d * d) as f64;
            }
        }
    }
    if sq < 25.0 {
        return 0.0;
    }
    (dot / (sq.sqrt() * tpl.norm as f64)) as f32
}

fn verify_red_silhouette_contrast(plane: &[u8], pw: u32, x0: u32, y0: u32, tpl: &GrayTemplate) -> bool {
    let tw = tpl.w as usize;
    let th = tpl.h as usize;
    let stride = pw as usize;
    let (mut fg_sum, mut fg_cnt) = (0u64, 0u64);
    let (mut bg_sum, mut bg_cnt) = (0u64, 0u64);
    for ty in 0..th {
        let row = (y0 as usize + ty) * stride + x0 as usize;
        let trow = ty * tw;
        for tx in 0..tw {
            let v = plane[row + tx] as u64;
            if tpl.fg_mask[trow + tx] > 0 {
                fg_sum += v;
                fg_cnt += 1;
            } else {
                bg_sum += v;
                bg_cnt += 1;
            }
        }
    }
    if fg_cnt == 0 || bg_cnt == 0 {
        return false;
    }
    let fg_mean = fg_sum as f32 / fg_cnt as f32;
    let bg_mean = bg_sum as f32 / bg_cnt as f32;
    fg_mean >= 36.0 && (fg_mean - bg_mean) >= 22.0
}

fn verify_color_patch_mae(img: &RgbImage, x0: u32, y0: u32, tpl: &GrayTemplate) -> bool {
    let tw = tpl.w as usize;
    let th = tpl.h as usize;
    let mut err = 0u64;
    let mut cnt = 0u64;
    for ty in 0..th {
        let trow = ty * tw;
        for tx in 0..tw {
            let tidx = trow + tx;
            if tpl.mask[tidx] == 0 {
                continue;
            }
            let p = img.get_pixel(x0 + tx as u32, y0 + ty as u32);
            let tr = tpl.rgb[tidx];
            err += (p[0] as i32 - tr[0] as i32).unsigned_abs() as u64
                + (p[1] as i32 - tr[1] as i32).unsigned_abs() as u64
                + (p[2] as i32 - tr[2] as i32).unsigned_abs() as u64;
            cnt += 3;
        }
    }
    cnt > 0 && (err as f32 / cnt as f32) <= 24.0
}

/// Detect textless raw scanlator logos on `img` inside vertical band `[skip_y_top, skip_y_bottom)`.
/// Uses 4x coarse-to-fine multi-scale ZNCC with strict color/red-signal verification so false
/// positives on ordinary artwork stay near zero and tall strips scan in milliseconds.
pub fn detect_visual_logos(
    img: &RgbImage,
    templates: &[VisualLogoTemplate],
    skip_y_top: u32,
    skip_y_bottom: u32,
) -> Vec<VisualLogoMatch> {
    let (w, h) = img.dimensions();
    if templates.is_empty() || w < 64 || h < 64 || skip_y_bottom <= skip_y_top + 24 {
        return Vec::new();
    }

    let need_red = templates.iter().any(|t| t.kind == TemplateMatchKind::RedSilhouette);
    let need_luma = templates.iter().any(|t| t.kind == TemplateMatchKind::ColorPatch);

    let red_plane = if need_red { Some(build_red_dominance_plane(img)) } else { None };
    let red_coarse = red_plane.as_ref().map(|p| downsample_4x(p, w, h));
    let luma_plane = if need_luma { Some(build_luma_plane(img)) } else { None };
    let luma_coarse = luma_plane.as_ref().map(|p| downsample_4x(p, w, h));

    let cy_start = skip_y_top / 4;
    let cy_end = (skip_y_bottom / 4).min(h / 4);

    let mut raw_matches: Vec<VisualLogoMatch> = Vec::new();

    for tpl in templates {
        let (fine_plane, coarse_data, coarse_thresh, fine_thresh) = match tpl.kind {
            TemplateMatchKind::RedSilhouette => (
                red_plane.as_ref().unwrap(),
                red_coarse.as_ref().unwrap(),
                0.56f32,
                0.70f32,
            ),
            TemplateMatchKind::ColorPatch => (
                luma_plane.as_ref().unwrap(),
                luma_coarse.as_ref().unwrap(),
                0.70f32,
                0.84f32,
            ),
        };
        let (c_plane, cw, ch) = coarse_data;

        for ((_, c_tpl), (_, f_tpl)) in tpl.coarse_scales.iter().zip(tpl.fine_scales.iter()) {
            if c_tpl.w >= *cw || c_tpl.h >= *ch || f_tpl.w >= w || f_tpl.h >= h {
                continue;
            }
            let max_cx = cw - c_tpl.w;
            let max_cy = cy_end.saturating_sub(c_tpl.h).min(ch - c_tpl.h);
            if max_cy <= cy_start {
                continue;
            }

            // Coarse scan with stride 2
            let mut candidates: Vec<(u32, u32, f32)> = Vec::new();
            for cy in (cy_start..=max_cy).step_by(2) {
                for cx in (0..=max_cx).step_by(2) {
                    // Quick skip for RedSilhouette: check center pixel or sample sparsity
                    if tpl.kind == TemplateMatchKind::RedSilhouette {
                        let sample_max = c_plane[(cy * cw + cx) as usize]
                            .max(c_plane[((cy + c_tpl.h / 2) * cw + (cx + c_tpl.w / 2)) as usize])
                            .max(c_plane[((cy + c_tpl.h / 4) * cw + (cx + c_tpl.w / 2)) as usize])
                            .max(c_plane[((cy + (c_tpl.h * 3) / 4) * cw + (cx + c_tpl.w / 2)) as usize]);
                        if sample_max < 14 {
                            continue;
                        }
                    }
                    let s = zncc_at(c_plane, *cw, cx, cy, c_tpl);
                    if s >= coarse_thresh {
                        candidates.push((cx, cy, s));
                    }
                }
            }

            // Refine top coarse peaks at 1x resolution
            candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
            let mut refined_peaks: Vec<(u32, u32)> = Vec::new();
            for (cx, cy, _) in candidates.into_iter().take(24) {
                if refined_peaks
                    .iter()
                    .any(|&(px, py)| px.abs_diff(cx) <= c_tpl.w / 2 && py.abs_diff(cy) <= c_tpl.h / 2)
                {
                    continue;
                }
                refined_peaks.push((cx, cy));

                let fx_center = cx * 4;
                let fy_center = cy * 4;
                let fx_min = fx_center.saturating_sub(6);
                let fy_min = fy_center.saturating_sub(6).max(skip_y_top);
                let fx_max = (fx_center + 6).min(w - f_tpl.w);
                let fy_max = (fy_center + 6).min(skip_y_bottom.saturating_sub(f_tpl.h)).min(h - f_tpl.h);

                let mut best = (0u32, 0u32, 0.0f32);
                for fy in (fy_min..=fy_max).step_by(2) {
                    for fx in (fx_min..=fx_max).step_by(2) {
                        let s = zncc_at(fine_plane, w, fx, fy, f_tpl);
                        if s > best.2 {
                            best = (fx, fy, s);
                        }
                    }
                }
                // 1px polish around best
                let px_min = best.0.saturating_sub(1);
                let py_min = best.1.saturating_sub(1).max(skip_y_top);
                let px_max = (best.0 + 1).min(w - f_tpl.w);
                let py_max = (best.1 + 1).min(h - f_tpl.h);
                for fy in py_min..=py_max {
                    for fx in px_min..=px_max {
                        let s = zncc_at(fine_plane, w, fx, fy, f_tpl);
                        if s > best.2 {
                            best = (fx, fy, s);
                        }
                    }
                }

                if best.2 >= fine_thresh {
                    let verified = match tpl.kind {
                        TemplateMatchKind::RedSilhouette => {
                            verify_red_silhouette_contrast(fine_plane, w, best.0, best.1, f_tpl)
                        }
                        TemplateMatchKind::ColorPatch => {
                            verify_color_patch_mae(img, best.0, best.1, f_tpl)
                        }
                    };
                    if verified {
                        raw_matches.push(VisualLogoMatch {
                            template_name: tpl.name.clone(),
                            kind: tpl.kind,
                            bbox: BBox::new(best.0 as i32, best.1 as i32, f_tpl.w as i32, f_tpl.h as i32),
                            score: best.2,
                        });
                    }
                }
            }
        }
    }

    // Non-maximum suppression across scales & templates
    raw_matches.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<VisualLogoMatch> = Vec::new();
    for m in raw_matches {
        let overlaps = kept.iter().any(|k| bbox_iou(k.bbox, m.bbox) >= 0.25);
        if !overlaps {
            kept.push(m);
        }
    }
    kept
}

fn bbox_iou(a: BBox, b: BBox) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = a.right().min(b.right());
    let y2 = a.bottom().min(b.bottom());
    if x2 <= x1 || y2 <= y1 {
        return 0.0;
    }
    let inter = ((x2 - x1) as f32) * ((y2 - y1) as f32);
    let union = (a.width * a.height + b.width * b.height) as f32 - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn detects_vortex_red_silhouette_on_panel_artwork_and_ignores_clean_art() {
        let tpl_path = Path::new("../../assets/branding/vortex-red-template.png");
        if !tpl_path.is_file() {
            return;
        }
        let tpl = VisualLogoTemplate::from_file(tpl_path).expect("load vortex template");
        assert_eq!(tpl.kind, TemplateMatchKind::RedSilhouette);

        // Build a synthetic 480x500 textured comic panel and composite a scaled (0.72x) red Vortex logo
        let mut img = RgbImage::from_fn(480, 500, |x, y| {
            let v = if ((x / 16) + (y / 16)) % 2 == 0 { 60 } else { 95 };
            Rgb([v, v + 8, v + 14])
        });
        let raw_mask = image::open(tpl_path).unwrap().to_luma8();
        let scaled = imageops::resize(
            &raw_mask,
            (raw_mask.width() as f32 * 0.72).round() as u32,
            (raw_mask.height() as f32 * 0.72).round() as u32,
            FilterType::Triangle,
        );
        let ox = 290u32;
        let oy = 310u32;
        for y in 0..scaled.height() {
            for x in 0..scaled.width() {
                let a = scaled.get_pixel(x, y)[0] as f32 / 255.0;
                if a > 0.05 {
                    let bg = img.get_pixel(ox + x, oy + y);
                    let r = ((1.0 - a) * bg[0] as f32 + a * 225.0).round() as u8;
                    let g = ((1.0 - a) * bg[1] as f32 + a * 22.0).round() as u8;
                    let b = ((1.0 - a) * bg[2] as f32 + a * 25.0).round() as u8;
                    img.put_pixel(ox + x, oy + y, Rgb([r, g, b]));
                }
            }
        }

        let found = detect_visual_logos(&img, &[tpl.clone()], 0, 500);
        assert_eq!(found.len(), 1, "expected 1 vortex match, got {found:?}");
        assert!((found[0].bbox.x - ox as i32).abs() <= 6);
        assert!((found[0].bbox.y - oy as i32).abs() <= 6);

        // Clean panel without red watermark must yield 0 matches
        let clean = RgbImage::from_fn(480, 500, |x, y| {
            let v = if ((x / 16) + (y / 16)) % 2 == 0 { 60 } else { 95 };
            Rgb([v, v + 8, v + 14])
        });
        let none = detect_visual_logos(&clean, &[tpl], 0, 500);
        assert!(none.is_empty(), "false positive on clean art: {none:?}");
    }
}
