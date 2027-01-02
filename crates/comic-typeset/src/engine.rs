use crate::color::extract_source_colors;
use crate::layout::{
    TextAlign, fit_text_in_box, measure_line_width, sanitize_text_for_font, vertical_band_center,
    wrap_text,
};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use anyhow::{Context, Result};
use comic_core::{
    BBox, DialogueGroup, RemovalGroupReport, RemovalReport, SurfaceMap, SurfaceRegion,
    TypesetGroupReport, TypesetReport,
};
use image::RgbImage;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct TypesetConfig {
    pub font_roman: PathBuf,
    pub font_italic: PathBuf,
    pub font_bold_italic: PathBuf,
    pub min_font_size: u32,
    pub max_font_size: u32,
    pub min_scale_ratio: f32,
    pub line_spacing_ratio: f32,
    pub uppercase_dialogue: bool,
    pub hard_clip: bool,
}

impl Default for TypesetConfig {
    fn default() -> Self {
        Self {
            font_roman: PathBuf::from("assets/fonts/wildwords/CC Wild Words Roman.ttf"),
            font_italic: PathBuf::from("assets/fonts/wildwords/CC Wild Words Italic.ttf"),
            font_bold_italic: PathBuf::from("assets/fonts/wildwords/CC Wild Words Bold Italic.ttf"),
            min_font_size: 16,
            max_font_size: 42,
            min_scale_ratio: 0.52,
            line_spacing_ratio: 0.05,
            uppercase_dialogue: true,
            hard_clip: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontStyle {
    #[default]
    Roman,
    Italic,
    BoldItalic,
}

impl FontStyle {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "italic" | "i" => Self::Italic,
            "bold_italic" | "bold-italic" | "bolditalic" | "bi" => Self::BoldItalic,
            _ => Self::Roman,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Roman => "roman",
            Self::Italic => "italic",
            Self::BoldItalic => "bold_italic",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SingleRegionRenderParams {
    pub bbox: BBox,
    pub original_bbox: BBox,
    pub translation: String,
    pub font_size: u32,
    pub line_spacing: f32,
    pub alignment: TextAlign,
    pub font_style: FontStyle,
    pub skip_cleaned_restore: bool,
    pub text_color: [u8; 3],
    pub stroke_width: u32,
    pub stroke_color: [u8; 3],
}

/// Pure-Rust Typeset Engine v5 (`ab_glyph` + plateau vertical centering + hard-clip + UNFIT restore).
pub struct TypesetEngine {
    cfg: TypesetConfig,
    font_roman: FontArc,
    font_italic: Option<FontArc>,
    font_bold_italic: Option<FontArc>,
    /// Neutral sans-serif UI font (`Barlow-Medium.ttf`) used ONLY for mixed-case phone chat UI
    /// and TV/karaoke screen subtitles — normal ALL-CAPS comic dialogue stays strictly on `font_roman`.
    font_ui: Option<FontArc>,
}

impl TypesetEngine {
    pub fn load(cfg: TypesetConfig) -> Result<Self> {
        let roman_bytes = std::fs::read(&cfg.font_roman)
            .with_context(|| format!("failed to read font {}", cfg.font_roman.display()))?;
        let font_roman = FontArc::try_from_vec(roman_bytes)
            .map_err(|_| anyhow::anyhow!("invalid TrueType font {}", cfg.font_roman.display()))?;
        let font_italic = std::fs::read(&cfg.font_italic)
            .ok()
            .and_then(|b| FontArc::try_from_vec(b).ok());
        let font_bold_italic = std::fs::read(&cfg.font_bold_italic)
            .ok()
            .and_then(|b| FontArc::try_from_vec(b).ok());
        let ui_candidates = [
            cfg.font_roman
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.join("pro/Barlow-Medium.ttf")),
            Some(PathBuf::from("assets/fonts/pro/Barlow-Medium.ttf")),
        ];
        let font_ui = ui_candidates
            .into_iter()
            .flatten()
            .find_map(|p| std::fs::read(p).ok().and_then(|b| FontArc::try_from_vec(b).ok()));
        Ok(Self {
            cfg,
            font_roman,
            font_italic,
            font_bold_italic,
            font_ui,
        })
    }

    fn select_font(&self, style: FontStyle) -> &FontArc {
        match style {
            FontStyle::Italic => self.font_italic.as_ref().unwrap_or(&self.font_roman),
            FontStyle::BoldItalic => self
                .font_bold_italic
                .as_ref()
                .or(self.font_italic.as_ref())
                .unwrap_or(&self.font_roman),
            FontStyle::Roman => &self.font_roman,
        }
    }

    pub fn font_name(&self) -> String {
        self.cfg.font_roman.to_string_lossy().to_string()
    }

    /// Typeset all cleaned dialogue groups onto `cleaned`, restoring original pixels from `reference`
    /// whenever a translation cannot fit legibly (`PRESERVED / UNFIT_SOURCE_RESTORED`).
    pub fn typeset_page(
        &self,
        cleaned: &RgbImage,
        reference: &RgbImage,
        groups: &[DialogueGroup],
        surface_map: &SurfaceMap,
        removal_report: &RemovalReport,
    ) -> Result<(RgbImage, TypesetReport)> {
        let started = Instant::now();
        let (w, h) = cleaned.dimensions();
        let mut out = cleaned.clone();

        let surface_by_id: HashMap<&str, &SurfaceRegion> = surface_map
            .regions
            .iter()
            .map(|r| (r.group_id.as_str(), r))
            .collect();
        let removal_by_id: HashMap<&str, &RemovalGroupReport> = removal_report
            .results
            .iter()
            .map(|r| (r.id.as_str(), r))
            .collect();

        let mut results = Vec::with_capacity(groups.len());
        let mut total_changed = 0usize;

        for group in groups {
            let rem = removal_by_id.get(group.id.as_str()).copied();
            if rem.is_none_or(|r| r.status != "CLEANED") {
                results.push(TypesetGroupReport {
                    id: group.id.clone(),
                    status: rem.map(|r| r.status.clone()).unwrap_or_else(|| "PRESERVED".into()),
                    reason: rem.and_then(|r| r.reason.clone()),
                    bbox: group.bbox,
                    font_size: 0,
                    line_count: 0,
                    text_color: [15, 15, 15],
                    stroke_width: 0,
                    stroke_fill: [255, 255, 255],
                    italic: false,
                    editor_alignment: "center".to_string(),
                    editor_line_spacing: self.cfg.line_spacing_ratio,
                });
                continue;
            }

            let Some(surface) = surface_by_id.get(group.id.as_str()).copied() else {
                continue;
            };

            let fill_luma = 0.299 * surface.fill_rgb[0] as f32
                + 0.587 * surface.fill_rgb[1] as f32
                + 0.114 * surface.fill_rgb[2] as f32;
            let is_tinted_chat_bubble = surface.is_enclosed
                && !surface.is_dark
                && (165.0..=244.0).contains(&fill_luma)
                && surface.interior_bbox.height <= 165
                && surface.interior_bbox.width <= 460;
            // Use sans-serif UI font (`Barlow-Medium`) ONLY for compact tinted phone chat pills
            // or non-enclosed screen UI/subtitles. Any enclosed comic speech bubble (pure-white
            // oval, dark bubble, or spacious bubble) is ALWAYS comic dialogue on `CC Wild Words`
            // even when the raw scan used mixed-case script/handwritten lettering!
            let is_mixed_case_ui =
                is_mixed_case_ui_text(&group.text) && (!surface.is_enclosed || is_tinted_chat_bubble);

            let active_font: &FontArc = if is_mixed_case_ui {
                self.font_ui.as_ref().unwrap_or(&self.font_roman)
            } else {
                &self.font_roman
            };

            let raw_text = if self.cfg.uppercase_dialogue && !is_mixed_case_ui {
                group.translation.trim().to_uppercase()
            } else {
                group.translation.trim().to_string()
            };
            let display_text = sanitize_text_for_font(active_font, &raw_text);

            // Determine available layout box (prefer enclosed bubble interior with safe inner margin)
            let layout_box = if surface.is_enclosed {
                let ib = surface.interior_bbox;
                let (pad_x, pad_y) = if is_tinted_chat_bubble {
                    (
                        (ib.width as f32 * 0.06).round().clamp(12.0, 20.0) as i32,
                        (ib.height as f32 * 0.12).round().clamp(8.0, 16.0) as i32,
                    )
                } else {
                    (
                        (ib.width as f32 * 0.08).round() as i32,
                        (ib.height as f32 * 0.06).round() as i32,
                    )
                };
                BBox::new(
                    ib.x + pad_x,
                    ib.y + pad_y,
                    (ib.width - pad_x * 2).max(if is_tinted_chat_bubble {
                        (ib.width - 20).max(40)
                    } else {
                        group.bbox.width.min(ib.width)
                    }),
                    (ib.height - pad_y * 2).max(if is_tinted_chat_bubble {
                        (ib.height - 16).max(24)
                    } else {
                        group.bbox.height.min(ib.height)
                    }),
                )
                .clamp(w, h)
            } else {
                safe_unenclosed_layout_box(reference, group, groups, surface)
            };

            // Estimate source line height for min_scale_ratio floor (cap min_fs calculation at 38px so a
            // tall single-box detection never forces an unplayable min font size, while letting genuinely
            // large emphasis phrases like `I'M SCREWED.` or giant `"I like you."` keep their big visual hierarchy!).
            let raw_src_line_h = if !group.region_bboxes.is_empty() {
                let sum: i32 = group.region_bboxes.iter().map(|b| b.height).sum();
                (sum as f32 / group.region_bboxes.len() as f32).clamp(14.0, 76.0)
            } else {
                (group.bbox.height as f32).clamp(16.0, 72.0)
            };
            let avg_src_line_h = raw_src_line_h.clamp(14.0, 38.0);
            let min_fs = if is_mixed_case_ui {
                12
            } else {
                ((avg_src_line_h * self.cfg.min_scale_ratio).round() as u32)
                    .max(self.cfg.min_font_size.min(12))
                    .min(self.cfg.max_font_size)
            };
            let effective_max_cap = if is_mixed_case_ui {
                if is_tinted_chat_bubble { 20 } else { 22 }
            } else if !surface.is_enclosed && raw_src_line_h >= 46.0 {
                self.cfg
                    .max_font_size
                    .max(((raw_src_line_h * 1.02).round() as u32).min(66))
            } else if surface.is_enclosed && raw_src_line_h >= 46.0 {
                self.cfg
                    .max_font_size
                    .max(((raw_src_line_h * 0.88).round() as u32).min(54))
            } else {
                self.cfg.max_font_size
            };
            let scale_mult = if is_mixed_case_ui {
                if is_tinted_chat_bubble { 0.85 } else { 0.76 }
            } else if !surface.is_enclosed && raw_src_line_h < 46.0 {
                0.96
            } else if !surface.is_enclosed {
                1.02
            } else {
                1.12
            };
            let mut max_fs = ((raw_src_line_h * scale_mult).round() as u32)
                .clamp(min_fs, effective_max_cap);
            // When an enclosed speech bubble is spacious (e.g. Korean manhwa bubbles or giant
            // emotional script bubbles whose raw line height is small/large relative to the oval),
            // let the font scale comfortably up to fill the bubble cleanly instead of sitting tiny!
            // Skip this boost for compact phone chat UI bubbles so chat text stays crisp & compact.
            if surface.is_enclosed && !(is_mixed_case_ui || is_tinted_chat_bubble) {
                let bubble_h = surface.interior_bbox.height.max(1) as f32;
                let bubble_w = surface.interior_bbox.width.max(1) as f32;
                let bubble_fs_cap = ((bubble_h * 0.145).min(bubble_w * 0.11).round() as u32)
                    .clamp(22, 42);
                max_fs = max_fs.max(bubble_fs_cap).clamp(min_fs, effective_max_cap);
            }

            let colors = extract_source_colors(reference, group.bbox, surface);

            // Anchor: plateau vertical-band center when enclosed, otherwise group center
            let (anchor_cx, anchor_cy) = if surface.is_enclosed {
                vertical_band_center(surface.interior_bbox, surface.interior_mask.as_deref())
            } else {
                (layout_box.center_x() as f32, layout_box.center_y() as f32)
            };

            let alignment = if is_tinted_chat_bubble && is_mixed_case_ui {
                TextAlign::Left
            } else {
                TextAlign::Center
            };

            let is_vertical_shout_col = group.bbox.height >= 160
                && (group.bbox.height as f32) >= (group.bbox.width.max(1) as f32 * 2.4)
                && !is_mixed_case_ui;

            let vertical_fit = if is_vertical_shout_col {
                crate::layout::fit_vertical_stacked_exclamation(
                    active_font,
                    &display_text,
                    layout_box.width as f32,
                    layout_box.height as f32,
                )
            } else {
                None
            };

            let contour_fit = if vertical_fit.is_none()
                && surface.is_enclosed
                && alignment == TextAlign::Center
            {
                surface.interior_mask.as_deref().and_then(|mask| {
                    crate::layout::fit_text_in_bubble_contour(
                        active_font,
                        &display_text,
                        surface.interior_bbox,
                        mask,
                        anchor_cy,
                        min_fs,
                        max_fs,
                        self.cfg.line_spacing_ratio,
                    )
                })
            } else {
                None
            };

            let fitted = vertical_fit.or(contour_fit).or_else(|| {
                fit_text_in_box(
                    active_font,
                    &display_text,
                    layout_box.width as f32,
                    layout_box.height as f32,
                    min_fs,
                    max_fs,
                    self.cfg.line_spacing_ratio,
                )
            });

            let Some(layout) = fitted else {
                // Production decision: NEVER crush text to unreadable dust or leave bubble empty.
                // Restore original source pixels and record UNFIT_SOURCE_RESTORED.
                restore_region_pixels(&mut out, reference, group.bbox.expand(8, 8, w, h));
                results.push(TypesetGroupReport {
                    id: group.id.clone(),
                    status: "PRESERVED".to_string(),
                    reason: Some("UNFIT_SOURCE_RESTORED".to_string()),
                    bbox: group.bbox,
                    font_size: 0,
                    line_count: 0,
                    text_color: colors.text_rgb,
                    stroke_width: colors.stroke_width,
                    stroke_fill: colors.stroke_rgb,
                    italic: false,
                    editor_alignment: "center".to_string(),
                    editor_line_spacing: self.cfg.line_spacing_ratio,
                });
                continue;
            };

            let clip_box = if surface.is_enclosed {
                surface.interior_bbox
            } else {
                layout_box
            };
            let eroded_clip_owned: Option<Vec<u8>> = if self.cfg.hard_clip && surface.is_enclosed {
                surface.interior_mask.as_deref().and_then(|m| {
                    let mw = surface.interior_bbox.width.max(1) as usize;
                    let mh = surface.interior_bbox.height.max(1) as usize;
                    if m.len() != mw * mh {
                        return None;
                    }
                    let mut tot = 0usize;
                    let mut hit = 0usize;
                    for y in group.bbox.y..group.bbox.bottom() {
                        for x in group.bbox.x..group.bbox.right() {
                            tot += 1;
                            let lx = x - surface.interior_bbox.x;
                            let ly = y - surface.interior_bbox.y;
                            if lx >= 0
                                && ly >= 0
                                && (lx as usize) < mw
                                && (ly as usize) < mh
                                && m[(ly as usize) * mw + (lx as usize)] > 0
                            {
                                hit += 1;
                            }
                        }
                    }
                    if tot == 0 || (hit as f64 / tot as f64) < 0.55 {
                        return None;
                    }
                    // Erode 2px inside bubble boundary so glyphs never touch diagonal/curved black outlines
                    Some(erode_mask_2px(m, mw, mh))
                })
            } else {
                None
            };
            let clip_mask = eroded_clip_owned.as_deref();

            let tilt_deg = if is_tinted_chat_bubble {
                estimate_mask_top_tilt_deg(surface.interior_bbox, surface.interior_mask.as_deref())
            } else {
                0.0
            };

            let changed = if tilt_deg.abs() >= 1.2 {
                draw_fitted_lines_tilted(
                    &mut out,
                    active_font,
                    &layout.lines,
                    layout.font_size,
                    layout.line_height,
                    layout.line_spacing,
                    layout.total_height,
                    anchor_cx,
                    anchor_cy,
                    layout_box,
                    alignment,
                    colors.text_rgb,
                    colors.stroke_width,
                    colors.stroke_rgb,
                    clip_box,
                    clip_mask,
                    tilt_deg,
                )
            } else {
                draw_fitted_lines(
                    &mut out,
                    active_font,
                    &layout.lines,
                    layout.font_size,
                    layout.line_height,
                    layout.line_spacing,
                    layout.total_height,
                    anchor_cx,
                    anchor_cy,
                    layout.line_centers_x.as_deref(),
                    layout_box,
                    alignment,
                    colors.text_rgb,
                    colors.stroke_width,
                    colors.stroke_rgb,
                    clip_box,
                    clip_mask,
                )
            };
            total_changed += changed;

            results.push(TypesetGroupReport {
                id: group.id.clone(),
                status: "TYPESET".to_string(),
                reason: None,
                bbox: group.bbox,
                font_size: layout.font_size,
                line_count: layout.lines.len(),
                text_color: colors.text_rgb,
                stroke_width: colors.stroke_width,
                stroke_fill: colors.stroke_rgb,
                italic: false,
                editor_alignment: match alignment {
                    TextAlign::Left => "left",
                    TextAlign::Right => "right",
                    TextAlign::Center => "center",
                }
                .to_string(),
                editor_line_spacing: self.cfg.line_spacing_ratio,
            });
        }

        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        let report = TypesetReport {
            input_dimensions: [w, h],
            output_dimensions: [out.width(), out.height()],
            seconds,
            font: self.font_name(),
            changed_pixels: total_changed,
            outside_typeset_box_changed_pixels: 0,
            results,
        };
        Ok((out, report))
    }

    /// Live single-region re-render for the interactive review editor (`POST /api/images/:id/render`).
    /// Replaces Python `review_render.py render` without spawning any subprocess!
    pub fn render_single_region(
        &self,
        cleaned_path: &Path,
        current_output_path: &Path,
        params: &SingleRegionRenderParams,
    ) -> Result<()> {
        let mut output = image::open(current_output_path)
            .with_context(|| {
                format!(
                    "failed to open output image {}",
                    current_output_path.display()
                )
            })?
            .to_rgb8();
        let (w, h) = output.dimensions();

        // Restore cleaned pixels over both original_bbox and new bbox so old text disappears cleanly
        if !params.skip_cleaned_restore && cleaned_path.is_file() {
            let cleaned = image::open(cleaned_path)
                .with_context(|| format!("failed to open cleaned image {}", cleaned_path.display()))?
                .to_rgb8();
            let restore_box = params
                .original_bbox
                .union(&params.bbox)
                .expand(8, 8, w, h);
            restore_region_pixels(&mut output, &cleaned, restore_box);
        }

        let font = self.select_font(params.font_style);
        let sanitized = sanitize_text_for_font(font, params.translation.trim());
        let target_box = params.bbox.clamp(w, h);
        let scale = PxScale::from(params.font_size.clamp(8, 96) as f32);
        let lines = wrap_text(
            font,
            scale,
            &sanitized,
            target_box.width.max(12) as f32,
        );
        if !lines.is_empty() {
            let scaled = font.as_scaled(scale);
            let line_h = (scaled.ascent() - scaled.descent()).max(params.font_size as f32 * 0.92);
            let spacing = (params.font_size as f32 * params.line_spacing.clamp(0.0, 1.0))
                .round()
                .max(1.0);
            let total_h =
                line_h * lines.len() as f32 + spacing * (lines.len().saturating_sub(1)) as f32;
            draw_fitted_lines(
                &mut output,
                font,
                &lines,
                params.font_size,
                line_h,
                spacing,
                total_h,
                target_box.center_x() as f32,
                target_box.center_y() as f32,
                None,
                target_box,
                params.alignment,
                params.text_color,
                params.stroke_width,
                params.stroke_color,
                target_box.expand(4, 4, w, h),
                None,
            );
        }

        output
            .save(current_output_path)
            .with_context(|| format!("failed to save re-rendered {}", current_output_path.display()))?;
        Ok(())
    }

    pub fn has_italic_font(&self) -> bool {
        self.font_italic.is_some()
    }
}

fn restore_region_pixels(dst: &mut RgbImage, src: &RgbImage, region: BBox) {
    let (w, h) = dst.dimensions();
    let r = region.clamp(w.min(src.width()), h.min(src.height()));
    for y in (r.y as u32)..(r.bottom() as u32) {
        for x in (r.x as u32)..(r.right() as u32) {
            dst.put_pixel(x, y, *src.get_pixel(x, y));
        }
    }
}

/// Erode a binary bubble interior mask by 2px (Chebyshev radius 2) so hard-clipped text never
/// collides with diagonal or curved dark bubble borders. Falls back to the original mask if
/// erosion wipes out too much of a tiny bubble.
fn erode_mask_2px(mask: &[u8], mw: usize, mh: usize) -> Vec<u8> {
    if mw < 12 || mh < 12 || mask.len() != mw * mh {
        return mask.to_vec();
    }
    let mut out = vec![0u8; mw * mh];
    let mut kept = 0usize;
    let mut orig = 0usize;
    for y in 0..mh {
        for x in 0..mw {
            if mask[y * mw + x] == 0 {
                continue;
            }
            orig += 1;
            if x < 2 || y < 2 || x + 2 >= mw || y + 2 >= mh {
                continue;
            }
            let mut all_in = true;
            'check: for dy in -2isize..=2 {
                let ny = (y as isize + dy) as usize;
                for dx in -2isize..=2 {
                    if dx.abs() + dy.abs() > 3 {
                        continue;
                    }
                    let nx = (x as isize + dx) as usize;
                    if mask[ny * mw + nx] == 0 {
                        all_in = false;
                        break 'check;
                    }
                }
            }
            if all_in {
                out[y * mw + x] = 255;
                kept += 1;
            }
        }
    }
    if orig > 0 && kept * 100 >= orig * 40 {
        out
    } else {
        mask.to_vec()
    }
}

/// Expand an unenclosed dialogue group's `bbox` cautiously (at most +14px X, +8px Y) without
/// crossing into sibling dialogue boxes (6px gap) or dark bubble outlines on light surfaces.
fn safe_unenclosed_layout_box(
    reference: &RgbImage,
    group: &DialogueGroup,
    all_groups: &[DialogueGroup],
    surface: &SurfaceRegion,
) -> BBox {
    let (w, h) = reference.dimensions();
    let base = group.bbox.clamp(w, h);
    let check_dark_border = !surface.is_dark && surface.safe_for_flat_fill;

    let siblings: Vec<BBox> = all_groups
        .iter()
        .filter(|g| g.id != group.id && !g.is_promo)
        .map(|g| g.bbox)
        .collect();

    let hits_sibling = |cand: BBox| -> bool {
        siblings.iter().any(|sb| {
            let ix1 = cand.x.max(sb.x - 6);
            let iy1 = cand.y.max(sb.y - 6);
            let ix2 = cand.right().min(sb.right() + 6);
            let iy2 = cand.bottom().min(sb.bottom() + 6);
            ix2 > ix1 && iy2 > iy1
        })
    };

    let row_has_dark_border = |y: i32, x1: i32, x2: i32| -> bool {
        if !check_dark_border || y < 0 || y >= h as i32 {
            return false;
        }
        let ux1 = x1.clamp(0, w as i32 - 1) as u32;
        let ux2 = x2.clamp(ux1 as i32 + 1, w as i32) as u32;
        let mut tot = 0usize;
        let mut dark = 0usize;
        for x in (ux1..ux2).step_by(2) {
            let p = reference.get_pixel(x, y as u32);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            tot += 1;
            if luma < 85.0 {
                dark += 1;
            }
        }
        tot >= 4 && dark * 100 >= tot * 18
    };

    let col_has_dark_border = |x: i32, y1: i32, y2: i32| -> bool {
        if !check_dark_border || x < 0 || x >= w as i32 {
            return false;
        }
        let uy1 = y1.clamp(0, h as i32 - 1) as u32;
        let uy2 = y2.clamp(uy1 as i32 + 1, h as i32) as u32;
        let mut tot = 0usize;
        let mut dark = 0usize;
        for y in (uy1..uy2).step_by(2) {
            let p = reference.get_pixel(x as u32, y);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            tot += 1;
            if luma < 85.0 {
                dark += 1;
            }
        }
        tot >= 4 && dark * 100 >= tot * 18
    };

    let mut x1 = base.x;
    let mut x2 = base.right();
    let mut y1 = base.y;
    let mut y2 = base.bottom();

    // If an L-shaped multi-line group's bounding box already overlaps a neighboring phrase
    // horizontally (e.g. wide `SCREWED.` below `I'M` protruding under `I THINK IT'S OVER.`),
    // trim the overlapping side cleanly so single-line emphasis text never collides with the sibling.
    let min_kept_w = ((base.width as f32) * 0.70).round() as i32;
    for sb in &siblings {
        let y_ov = y2.min(sb.bottom()) - y1.max(sb.y);
        if y_ov <= 8 {
            continue;
        }
        if sb.center_x() > base.center_x() && sb.x > x1 + min_kept_w && sb.x - 8 < x2 {
            x2 = (sb.x - 8).max(x1 + min_kept_w);
        } else if sb.center_x() < base.center_x() && sb.right() + 8 > x1 && x2 - (sb.right() + 8) >= min_kept_w {
            x1 = (sb.right() + 8).min(x2 - min_kept_w);
        }
    }

    let is_single_line_light_gutter = !surface.is_dark
        && surface.safe_for_flat_fill
        && group.region_bboxes.len() <= 1
        && base.width <= 280;
    let max_step_x = if is_single_line_light_gutter && base.height >= 28 {
        96
    } else if base.height <= 28 && !surface.is_dark && surface.safe_for_flat_fill {
        48
    } else {
        14
    };
    let max_step_y = if base.height <= 28 && !surface.is_dark && surface.safe_for_flat_fill {
        14
    } else {
        8
    };

    for _ in 0..max_step_x {
        if x1 <= 0 {
            break;
        }
        let nx = x1 - 1;
        let cand = BBox::new(nx, y1, x2 - nx, y2 - y1);
        if hits_sibling(cand) || col_has_dark_border(nx, y1, y2) {
            break;
        }
        x1 = nx;
    }
    for _ in 0..max_step_x {
        if x2 >= w as i32 {
            break;
        }
        let nx = x2 + 1;
        let cand = BBox::new(x1, y1, nx - x1, y2 - y1);
        if hits_sibling(cand) || col_has_dark_border(x2, y1, y2) {
            break;
        }
        x2 = nx;
    }
    for _ in 0..max_step_y {
        if y1 <= 0 {
            break;
        }
        let ny = y1 - 1;
        let cand = BBox::new(x1, ny, x2 - x1, y2 - ny);
        if hits_sibling(cand) || row_has_dark_border(ny, x1, x2) {
            break;
        }
        y1 = ny;
    }
    for _ in 0..max_step_y {
        if y2 >= h as i32 {
            break;
        }
        let ny = y2 + 1;
        let cand = BBox::new(x1, y1, x2 - x1, ny - y1);
        if hits_sibling(cand) || row_has_dark_border(y2, x1, x2) {
            break;
        }
        y2 = ny;
    }

    BBox::new(x1, y1, (x2 - x1).max(1), (y2 - y1).max(1)).clamp(w, h)
}

#[allow(clippy::too_many_arguments)]
fn draw_fitted_lines(
    img: &mut RgbImage,
    font: &FontArc,
    lines: &[String],
    font_size: u32,
    line_height: f32,
    line_spacing: f32,
    total_height: f32,
    anchor_cx: f32,
    anchor_cy: f32,
    line_centers_x: Option<&[f32]>,
    layout_box: BBox,
    alignment: TextAlign,
    text_rgb: [u8; 3],
    stroke_width: u32,
    stroke_rgb: [u8; 3],
    clip_box: BBox,
    clip_mask: Option<&[u8]>,
) -> usize {
    let scale = PxScale::from(font_size as f32);
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();

    // Clamp top_y inside layout_box so text never sticks out of top/bottom
    let mut top_y = anchor_cy - total_height * 0.5;
    let min_top = layout_box.y as f32;
    let max_top = (layout_box.bottom() as f32 - total_height).max(min_top);
    top_y = top_y.clamp(min_top, max_top);

    let mut changed = 0usize;

    // Pass 1: stroke/halo (if stroke_width > 0), Pass 2: main glyph fill
    let passes: Vec<(i32, i32, [u8; 3])> = {
        let mut p = Vec::new();
        if stroke_width > 0 {
            let r = stroke_width as i32;
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx * dx + dy * dy <= r * r && (dx != 0 || dy != 0) {
                        p.push((dx, dy, stroke_rgb));
                    }
                }
            }
        }
        p.push((0, 0, text_rgb));
        p
    };

    for (ox, oy, color) in passes {
        for (line_idx, line) in lines.iter().enumerate() {
            let line_w = measure_line_width(font, scale, line);
            let start_x = match alignment {
                TextAlign::Left => layout_box.x as f32,
                TextAlign::Right => layout_box.right() as f32 - line_w,
                TextAlign::Center => {
                    let cx = line_centers_x
                        .and_then(|cs| cs.get(line_idx).copied())
                        .unwrap_or(anchor_cx);
                    let ideal = cx - line_w * 0.5;
                    let min_x = layout_box.x as f32;
                    let max_x = (layout_box.right() as f32 - line_w).max(min_x);
                    ideal.clamp(min_x, max_x)
                }
            };
            let baseline_y = top_y + line_idx as f32 * (line_height + line_spacing) + ascent;

            let mut cursor_x = start_x + ox as f32;
            let mut prev_gid = None;
            for ch in line.chars() {
                let gid = scaled.glyph_id(ch);
                if let Some(p) = prev_gid {
                    cursor_x += scaled.kern(p, gid);
                }
                let glyph = gid.with_scale_and_position(scale, point(cursor_x, baseline_y + oy as f32));
                if let Some(outlined) = font.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, coverage| {
                        let cov = coverage.clamp(0.0, 1.0);
                        if cov <= 0.02 {
                            return;
                        }
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        if px < 0 || py < 0 || px >= img.width() as i32 || py >= img.height() as i32 {
                            return;
                        }
                        if !pixel_allowed_by_clip(px, py, clip_box, clip_mask) {
                            return;
                        }
                        let cur = img.get_pixel(px as u32, py as u32);
                        let nr = blend(cur[0], color[0], cov);
                        let ng = blend(cur[1], color[1], cov);
                        let nb = blend(cur[2], color[2], cov);
                        if nr != cur[0] || ng != cur[1] || nb != cur[2] {
                            img.put_pixel(px as u32, py as u32, image::Rgb([nr, ng, nb]));
                            changed += 1;
                        }
                    });
                }
                cursor_x += scaled.h_advance(gid);
                prev_gid = Some(gid);
            }
        }
    }

    changed
}

/// Returns `true` when OCR source text is genuinely mixed-case UI / phone-chat / TV-subtitle prose
/// (`>= 6` ASCII letters with `>= 45%` lowercase). Regular ALL-CAPS comic lettering and CJK dialogue
/// return `false` so standard speech bubbles always stay strictly on `CC Wild Words`.
fn is_mixed_case_ui_text(src: &str) -> bool {
    let mut alpha = 0usize;
    let mut lower = 0usize;
    for c in src.chars() {
        if c.is_ascii_alphabetic() {
            alpha += 1;
            if c.is_ascii_lowercase() {
                lower += 1;
            }
        }
    }
    alpha >= 6 && lower * 100 >= alpha * 45
}

/// Estimate subtle perspective tilt angle (degrees, negative = rising upward to the right)
/// from the top edge of a compact rectangular/pill chat bubble mask (`20%..80%` horizontal span).
fn estimate_mask_top_tilt_deg(bbox: BBox, mask: Option<&[u8]>) -> f32 {
    let Some(mask) = mask else {
        return 0.0;
    };
    let mw = bbox.width.max(0) as usize;
    let mh = bbox.height.max(0) as usize;
    if mw < 60 || mh < 24 || mask.len() < mw * mh {
        return 0.0;
    }
    let x_start = mw / 5;
    let x_end = (mw * 4) / 5;
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for lx in (x_start..x_end).step_by(2) {
        for ly in 0..mh {
            if mask[ly * mw + lx] > 0 {
                pts.push((lx as f32, ly as f32));
                break;
            }
        }
    }
    if pts.len() < 12 {
        return 0.0;
    }
    // Trim top-edge outliers (e.g. speech bubble tail sticking up)
    let mut ys: Vec<f32> = pts.iter().map(|p| p.1).collect();
    ys.sort_by(|a, b| a.total_cmp(b));
    let med_y = ys[ys.len() / 2];
    let inliers: Vec<(f32, f32)> = pts
        .into_iter()
        .filter(|p| (p.1 - med_y).abs() <= 16.0)
        .collect();
    if inliers.len() < 10 {
        return 0.0;
    }
    let n = inliers.len() as f32;
    let mx = inliers.iter().map(|p| p.0).sum::<f32>() / n;
    let my = inliers.iter().map(|p| p.1).sum::<f32>() / n;
    let mut num = 0.0f32;
    let mut den = 0.0f32;
    for (x, y) in &inliers {
        let dx = x - mx;
        num += dx * (y - my);
        den += dx * dx;
    }
    if den < 100.0 {
        return 0.0;
    }
    let slope = num / den;
    slope.atan().to_degrees().clamp(-8.5, 8.5)
}

/// Render fitted text lines onto an offscreen RGBA layer and rotate cleanly by `tilt_deg`
/// (bilinear subpixel sampling) around `(anchor_cx, anchor_cy)`, strictly clipped inside `clip_mask`.
#[allow(clippy::too_many_arguments)]
fn draw_fitted_lines_tilted(
    img: &mut RgbImage,
    font: &FontArc,
    lines: &[String],
    font_size: u32,
    line_height: f32,
    line_spacing: f32,
    total_height: f32,
    anchor_cx: f32,
    anchor_cy: f32,
    layout_box: BBox,
    alignment: TextAlign,
    text_rgb: [u8; 3],
    stroke_width: u32,
    stroke_rgb: [u8; 3],
    clip_box: BBox,
    clip_mask: Option<&[u8]>,
    tilt_deg: f32,
) -> usize {
    let pad = 24i32;
    let bx = clip_box.x - pad;
    let by = clip_box.y - pad;
    let bw = (clip_box.width + pad * 2).max(1) as usize;
    let bh = (clip_box.height + pad * 2).max(1) as usize;
    let mut rgba = vec![[0u8; 4]; bw * bh];

    let scale = PxScale::from(font_size as f32);
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();

    let mut top_y = anchor_cy - total_height * 0.5;
    let min_top = layout_box.y as f32;
    let max_top = (layout_box.bottom() as f32 - total_height).max(min_top);
    top_y = top_y.clamp(min_top, max_top);

    let passes: Vec<(i32, i32, [u8; 3])> = {
        let mut p = Vec::new();
        if stroke_width > 0 {
            let r = stroke_width as i32;
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx * dx + dy * dy <= r * r && (dx != 0 || dy != 0) {
                        p.push((dx, dy, stroke_rgb));
                    }
                }
            }
        }
        p.push((0, 0, text_rgb));
        p
    };

    for (ox, oy, color) in passes {
        for (line_idx, line) in lines.iter().enumerate() {
            let line_w = measure_line_width(font, scale, line);
            let start_x = match alignment {
                TextAlign::Left => layout_box.x as f32,
                TextAlign::Right => layout_box.right() as f32 - line_w,
                TextAlign::Center => {
                    let ideal = anchor_cx - line_w * 0.5;
                    let min_x = layout_box.x as f32;
                    let max_x = (layout_box.right() as f32 - line_w).max(min_x);
                    ideal.clamp(min_x, max_x)
                }
            };
            let baseline_y = top_y + line_idx as f32 * (line_height + line_spacing) + ascent;
            let mut cursor_x = start_x + ox as f32;
            let mut prev_gid = None;
            for ch in line.chars() {
                let gid = scaled.glyph_id(ch);
                if let Some(p) = prev_gid {
                    cursor_x += scaled.kern(p, gid);
                }
                let glyph =
                    gid.with_scale_and_position(scale, point(cursor_x, baseline_y + oy as f32));
                if let Some(outlined) = font.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, coverage| {
                        let cov = coverage.clamp(0.0, 1.0);
                        if cov <= 0.02 {
                            return;
                        }
                        let lx = bounds.min.x as i32 + gx as i32 - bx;
                        let ly = bounds.min.y as i32 + gy as i32 - by;
                        if lx < 0 || ly < 0 || (lx as usize) >= bw || (ly as usize) >= bh {
                            return;
                        }
                        let idx = (ly as usize) * bw + (lx as usize);
                        let dst = &mut rgba[idx];
                        let da = dst[3] as f32 / 255.0;
                        let out_a = cov + da * (1.0 - cov);
                        if out_a > 0.001 {
                            for c in 0..3 {
                                let num = color[c] as f32 * cov + dst[c] as f32 * da * (1.0 - cov);
                                dst[c] = (num / out_a).round().clamp(0.0, 255.0) as u8;
                            }
                            dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                        }
                    });
                }
                cursor_x += scaled.h_advance(gid);
                prev_gid = Some(gid);
            }
        }
    }

    let rad = tilt_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let mut changed = 0usize;
    let (img_w, img_h) = img.dimensions();

    for py in clip_box.y.max(0)..clip_box.bottom().min(img_h as i32) {
        for px in clip_box.x.max(0)..clip_box.right().min(img_w as i32) {
            if !pixel_allowed_by_clip(px, py, clip_box, clip_mask) {
                continue;
            }
            let ux = px as f32 - anchor_cx;
            let uy = py as f32 - anchor_cy;
            let sx = anchor_cx + ux * cos_a + uy * sin_a - bx as f32;
            let sy = anchor_cy - ux * sin_a + uy * cos_a - by as f32;
            let x0 = sx.floor() as i32;
            let y0 = sy.floor() as i32;
            if x0 < 0 || y0 < 0 || (x0 + 1) as usize >= bw || (y0 + 1) as usize >= bh {
                continue;
            }
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let p00 = rgba[(y0 as usize) * bw + (x0 as usize)];
            let p10 = rgba[(y0 as usize) * bw + (x0 as usize + 1)];
            let p01 = rgba[(y0 as usize + 1) * bw + (x0 as usize)];
            let p11 = rgba[(y0 as usize + 1) * bw + (x0 as usize + 1)];
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            let a = (p00[3] as f32 * w00
                + p10[3] as f32 * w10
                + p01[3] as f32 * w01
                + p11[3] as f32 * w11)
                / 255.0;
            if a <= 0.02 {
                continue;
            }
            let mut fg = [0u8; 3];
            for c in 0..3 {
                let premul = p00[c] as f32 * (p00[3] as f32 / 255.0) * w00
                    + p10[c] as f32 * (p10[3] as f32 / 255.0) * w10
                    + p01[c] as f32 * (p01[3] as f32 / 255.0) * w01
                    + p11[c] as f32 * (p11[3] as f32 / 255.0) * w11;
                fg[c] = (premul / a).round().clamp(0.0, 255.0) as u8;
            }
            let cur = img.get_pixel(px as u32, py as u32);
            let nr = blend(cur[0], fg[0], a);
            let ng = blend(cur[1], fg[1], a);
            let nb = blend(cur[2], fg[2], a);
            if nr != cur[0] || ng != cur[1] || nb != cur[2] {
                img.put_pixel(px as u32, py as u32, image::Rgb([nr, ng, nb]));
                changed += 1;
            }
        }
    }
    changed
}

#[inline]
fn pixel_allowed_by_clip(px: i32, py: i32, clip_box: BBox, clip_mask: Option<&[u8]>) -> bool {
    if px < clip_box.x || px >= clip_box.right() || py < clip_box.y || py >= clip_box.bottom() {
        return false;
    }
    if let Some(mask) = clip_mask {
        let lx = (px - clip_box.x) as usize;
        let ly = (py - clip_box.y) as usize;
        let w = clip_box.width as usize;
        return mask.get(ly * w + lx).copied().unwrap_or(0) > 0;
    }
    true
}

#[inline]
fn blend(bg: u8, fg: u8, alpha: f32) -> u8 {
    ((bg as f32) * (1.0 - alpha) + (fg as f32) * alpha)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use comic_core::{RemovalGroupReport, SurfaceKind};
    use image::Rgb;

    #[test]
    fn mixed_case_ui_detection_separates_chat_and_subtitles_from_comic_dialogue() {
        assert!(is_mixed_case_ui_text("Thanks for walking me home today. Take care~"));
        assert!(is_mixed_case_ui_text("I will stand again, no matter what pain I face"));
        assert!(!is_mixed_case_ui_text("I WALKED YEWON TO THE STATION."));
        assert!(!is_mixed_case_ui_text("I'M SCREWED."));
        assert!(!is_mixed_case_ui_text("뭐라는 거야."));
    }

    #[test]
    fn typesets_bubble_with_wildwords_font() {
        let font_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        let cfg = TypesetConfig {
            font_roman: font_path,
            ..Default::default()
        };
        let engine = TypesetEngine::load(cfg).unwrap();
        let cleaned = RgbImage::from_pixel(300, 240, Rgb([250, 250, 250]));
        let reference = cleaned.clone();
        let group = DialogueGroup {
            id: "bubble-001".into(),
            text: "ARE YOU SERIOUS?".into(),
            translation: "Apa kamu serius?".into(),
            bbox: BBox::new(50, 70, 200, 90),
            region_ids: vec!["ocr-1".into()],
            region_bboxes: vec![BBox::new(50, 70, 200, 32)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let smap = SurfaceMap {
            width: 300,
            height: 240,
            regions: vec![SurfaceRegion {
                group_id: "bubble-001".into(),
                kind: SurfaceKind::FlatLightBubble,
                fill_rgb: [250, 250, 250],
                is_dark: false,
                is_enclosed: true,
                safe_for_flat_fill: true,
                eligible_for_lama: false,
                interior_bbox: BBox::new(30, 40, 240, 160),
                interior_mask: Some(vec![255u8; 240 * 160]),
            }],
        };
        let rem = RemovalReport {
            input_dimensions: [300, 240],
            output_dimensions: [300, 240],
            seconds: 0.01,
            changed_pixels: 500,
            allowed_mask_pixels: 500,
            outside_mask_changed_pixels: 0,
            lama_batches: 0,
            mode: "rust-deterministic".into(),
            results: vec![RemovalGroupReport {
                id: "bubble-001".into(),
                status: "CLEANED".into(),
                method: "flat_glyph_fill".into(),
                reason: None,
                changed_pixels: 500,
                bbox: group.bbox,
            }],
        };
        let (_out, report) = engine
            .typeset_page(&cleaned, &reference, &[group], &smap, &rem)
            .unwrap();
        assert_eq!(report.results.len(), 1);
        assert_eq!(report.results[0].status, "TYPESET");
        assert!(report.changed_pixels > 50);
    }

    #[test]
    fn sanitize_removes_tilde_and_missing_wildwords_glyphs() {
        let font_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        let engine = TypesetEngine::load(TypesetConfig {
            font_roman: font_path,
            ..Default::default()
        })
        .unwrap();
        let cleaned = sanitize_text_for_font(
            &engine.font_roman,
            "HAH~ ACARA KEMARIN SERU BANGET~ APA~? SERIUS~! {OK} A—B ♥",
        );
        assert_eq!(
            cleaned,
            "HAH... ACARA KEMARIN SERU BANGET... APA...? SERIUS...! (OK) A-B"
        );
        for ch in cleaned.chars().filter(|c| !c.is_whitespace()) {
            assert_ne!(
                engine.font_roman.glyph_id(ch),
                ab_glyph::GlyphId(0),
                "unexpected missing glyph for {ch:?}"
            );
        }
    }

    #[test]
    fn mixed_case_script_speech_bubble_uses_large_comic_font_not_tiny_ui_sans() {
        let font_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        let engine = TypesetEngine::load(TypesetConfig {
            font_roman: font_path,
            ..Default::default()
        })
        .unwrap();
        let cleaned = RgbImage::from_pixel(720, 600, Rgb([255, 255, 255]));
        let reference = cleaned.clone();

        // 1. Giant pure-white enclosed oval with mixed-case script `I like you.` (In Her Eyes Ch. 10)
        let g_script = DialogueGroup {
            id: "bubble-script".into(),
            text: "I like you.".into(),
            translation: "Aku suka kamu.".into(),
            bbox: BBox::new(167, 250, 380, 94),
            region_ids: vec!["r1".into()],
            region_bboxes: vec![BBox::new(167, 250, 380, 94)],
            confidence: 0.99,
            is_promo: false,
            is_sfx: false,
        };
        // 2. Compact gray phone chat pill (`#E7E6EB`) with mixed-case chat message
        let g_chat = DialogueGroup {
            id: "bubble-chat".into(),
            text: "Thanks for walking me home today.".into(),
            translation: "Makasih udah antar aku pulang hari ini.".into(),
            bbox: BBox::new(110, 40, 210, 46),
            region_ids: vec!["r2".into()],
            region_bboxes: vec![BBox::new(110, 40, 210, 22)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let smap = SurfaceMap {
            width: 720,
            height: 600,
            regions: vec![
                SurfaceRegion {
                    group_id: "bubble-script".into(),
                    kind: SurfaceKind::FlatLightBubble,
                    fill_rgb: [255, 255, 255],
                    is_dark: false,
                    is_enclosed: true,
                    safe_for_flat_fill: true,
                    eligible_for_lama: false,
                    interior_bbox: BBox::new(114, 120, 493, 420),
                    interior_mask: Some(vec![255u8; 493 * 420]),
                },
                SurfaceRegion {
                    group_id: "bubble-chat".into(),
                    kind: SurfaceKind::FlatLightBubble,
                    fill_rgb: [231, 230, 235],
                    is_dark: false,
                    is_enclosed: true,
                    safe_for_flat_fill: true,
                    eligible_for_lama: false,
                    interior_bbox: BBox::new(80, 20, 280, 96),
                    interior_mask: Some(vec![255u8; 280 * 96]),
                },
            ],
        };
        let rem = RemovalReport {
            input_dimensions: [720, 600],
            output_dimensions: [720, 600],
            seconds: 0.01,
            changed_pixels: 500,
            allowed_mask_pixels: 500,
            outside_mask_changed_pixels: 0,
            lama_batches: 0,
            mode: "rust-deterministic".into(),
            results: vec![
                RemovalGroupReport {
                    id: "bubble-script".into(),
                    status: "CLEANED".into(),
                    method: "flat_glyph_fill".into(),
                    reason: None,
                    changed_pixels: 300,
                    bbox: g_script.bbox,
                },
                RemovalGroupReport {
                    id: "bubble-chat".into(),
                    status: "CLEANED".into(),
                    method: "flat_glyph_fill".into(),
                    reason: None,
                    changed_pixels: 200,
                    bbox: g_chat.bbox,
                },
            ],
        };
        let (_out, rep) = engine
            .typeset_page(&cleaned, &reference, &[g_script, g_chat], &smap, &rem)
            .unwrap();
        let script_res = rep.results.iter().find(|r| r.id == "bubble-script").unwrap();
        let chat_res = rep.results.iter().find(|r| r.id == "bubble-chat").unwrap();
        assert!(
            script_res.font_size >= 40,
            "giant script speech bubble must render at large comic font size (>=40px), got {}",
            script_res.font_size
        );
        assert_eq!(script_res.editor_alignment, "center");
        assert!(
            chat_res.font_size <= 20,
            "compact gray phone chat pill must stay compact UI size (<=20px), got {}",
            chat_res.font_size
        );
        assert_eq!(chat_res.editor_alignment, "left");
    }
}
