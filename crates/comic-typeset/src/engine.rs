use crate::color::extract_source_colors;
use crate::layout::{
    TextAlign, fit_text_in_box, measure_line_width, sanitize_text_for_font, vertical_band_center,
    wrap_text,
};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use anyhow::{Context, Result};
use comic_core::{
    BBox, DialogueGroup, RemovalGroupReport, RemovalReport, SurfaceKind, SurfaceMap,
    SurfaceRegion, TypesetGroupReport, TypesetReport,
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
    pub font_display: PathBuf,
    pub font_narration: PathBuf,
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
            font_display: PathBuf::from("assets/fonts/pro/BarlowCondensed-ExtraBold.ttf"),
            font_narration: PathBuf::from("assets/fonts/pro/Barlow-Bold.ttf"),
            min_font_size: 16,
            max_font_size: 46,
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
    Display,
    Narration,
}

impl FontStyle {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "italic" | "i" => Self::Italic,
            "bold_italic" | "bold-italic" | "bolditalic" | "bi" | "shout" => Self::BoldItalic,
            "display" | "impact" | "condensed" => Self::Display,
            "narration" | "caption" | "sans" => Self::Narration,
            _ => Self::Roman,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Roman => "roman",
            Self::Italic => "italic",
            Self::BoldItalic => "bold_italic",
            Self::Display => "display",
            Self::Narration => "narration",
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

/// Pure-Rust Pro Scanlation Typeset Engine v6 (`ab_glyph` + role-based multi-font + Knuth-Plass
/// balanced anti-orphan wrapping + plateau vertical centering + hard-clip + crisp artwork halo).
pub struct TypesetEngine {
    cfg: TypesetConfig,
    font_roman: FontArc,
    font_italic: Option<FontArc>,
    font_bold_italic: Option<FontArc>,
    font_display: Option<FontArc>,
    font_narration: Option<FontArc>,
}

fn load_optional_font(path: &Path, roman_path: &Path, rel_fallback: &str) -> Option<FontArc> {
    if let Ok(b) = std::fs::read(path) {
        if let Ok(f) = FontArc::try_from_vec(b) {
            return Some(f);
        }
    }
    // Resolve relative to `assets/fonts` ancestor of `roman_path` (works regardless of CWD)
    if let Some(fonts_root) = roman_path.parent().and_then(|p| p.parent()) {
        let candidate = fonts_root.join(rel_fallback);
        if let Ok(b) = std::fs::read(&candidate) {
            if let Ok(f) = FontArc::try_from_vec(b) {
                return Some(f);
            }
        }
    }
    None
}

impl TypesetEngine {
    pub fn load(cfg: TypesetConfig) -> Result<Self> {
        let roman_bytes = std::fs::read(&cfg.font_roman)
            .with_context(|| format!("failed to read font {}", cfg.font_roman.display()))?;
        let font_roman = FontArc::try_from_vec(roman_bytes)
            .map_err(|_| anyhow::anyhow!("invalid TrueType font {}", cfg.font_roman.display()))?;
        let font_italic = load_optional_font(
            &cfg.font_italic,
            &cfg.font_roman,
            "wildwords/CC Wild Words Italic.ttf",
        );
        let font_bold_italic = load_optional_font(
            &cfg.font_bold_italic,
            &cfg.font_roman,
            "wildwords/CC Wild Words Bold Italic.ttf",
        );
        let font_display = load_optional_font(
            &cfg.font_display,
            &cfg.font_roman,
            "pro/BarlowCondensed-ExtraBold.ttf",
        );
        let font_narration = load_optional_font(
            &cfg.font_narration,
            &cfg.font_roman,
            "pro/Barlow-Bold.ttf",
        );
        Ok(Self {
            cfg,
            font_roman,
            font_italic,
            font_bold_italic,
            font_display,
            font_narration,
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
            FontStyle::Display => self
                .font_display
                .as_ref()
                .or(self.font_bold_italic.as_ref())
                .unwrap_or(&self.font_roman),
            FontStyle::Narration => self.font_narration.as_ref().unwrap_or(&self.font_roman),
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

            let font_style = choose_bubble_font_style(group, surface);
            let font = self.select_font(font_style);
            let is_italic_style = matches!(font_style, FontStyle::Italic | FontStyle::BoldItalic);

            let raw_text = if self.cfg.uppercase_dialogue {
                group.translation.trim().to_uppercase()
            } else {
                group.translation.trim().to_string()
            };
            let display_text = sanitize_text_for_font(font, &raw_text);

            // Determine available layout box (prefer enclosed bubble interior with safe inner margin)
            let layout_box = if surface.is_enclosed {
                let ib = surface.interior_bbox;
                let pad_x = (ib.width as f32 * 0.08).round() as i32;
                let pad_y = (ib.height as f32 * 0.06).round() as i32;
                BBox::new(
                    ib.x + pad_x,
                    ib.y + pad_y,
                    (ib.width - pad_x * 2).max(group.bbox.width.min(ib.width)),
                    (ib.height - pad_y * 2).max(group.bbox.height.min(ib.height)),
                )
                .clamp(w, h)
            } else {
                safe_unenclosed_layout_box(reference, group, groups, surface)
            };

            // Estimate source line height for min_scale_ratio floor (cap higher for Display headlines)
            let line_h_cap = if font_style == FontStyle::Display { 52.0 } else { 38.0 };
            let avg_src_line_h = if !group.region_bboxes.is_empty() {
                let sum: i32 = group.region_bboxes.iter().map(|b| b.height).sum();
                (sum as f32 / group.region_bboxes.len() as f32).clamp(14.0, line_h_cap)
            } else {
                (group.bbox.height as f32).clamp(16.0, line_h_cap)
            };
            let min_fs = ((avg_src_line_h * self.cfg.min_scale_ratio).round() as u32)
                .max(self.cfg.min_font_size.min(12))
                .min(self.cfg.max_font_size);
            let scale_boost = if font_style == FontStyle::Display { 1.28 } else { 1.12 };
            let mut max_fs = ((avg_src_line_h * scale_boost).round() as u32)
                .clamp(min_fs, self.cfg.max_font_size);
            // When an enclosed speech bubble is spacious (e.g. Korean manhwa bubbles whose raw
            // Hangul line height is small relative to the oval), let the font scale comfortably
            // up to fill the bubble cleanly instead of sitting tiny in the middle!
            if surface.is_enclosed {
                let bubble_h = surface.interior_bbox.height.max(1) as f32;
                let bubble_w = surface.interior_bbox.width.max(1) as f32;
                let bubble_fs_cap = ((bubble_h * 0.145).min(bubble_w * 0.11).round() as u32)
                    .clamp(22, 34);
                max_fs = max_fs.max(bubble_fs_cap).clamp(min_fs, self.cfg.max_font_size);
            }

            let mut colors = extract_source_colors(reference, group.bbox, surface);

            // Anchor: plateau vertical-band center when enclosed, otherwise group center
            let (anchor_cx, anchor_cy) = if surface.is_enclosed {
                vertical_band_center(surface.interior_bbox, surface.interior_mask.as_deref())
            } else {
                (layout_box.center_x() as f32, layout_box.center_y() as f32)
            };

            let contour_fit = if surface.is_enclosed && font_style != FontStyle::Narration {
                surface.interior_mask.as_deref().and_then(|mask| {
                    crate::layout::fit_text_in_bubble_contour(
                        font,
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

            let fitted = contour_fit.or_else(|| {
                fit_text_in_box(
                    font,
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
                    italic: is_italic_style,
                    editor_alignment: "center".to_string(),
                    editor_line_spacing: self.cfg.line_spacing_ratio,
                });
                continue;
            };

            // Scale halo stroke thickness smoothly with font size on artwork/display text so thick
            // pro Kiryuu/Lumoscomic outlines never look thin on big titles or blobby on tiny notes.
            if colors.stroke_width >= 3 {
                colors.stroke_width = ((layout.font_size as f32 * 0.14).round() as u32).clamp(3, 5);
            }

            let clip_box = if surface.is_enclosed {
                surface.interior_bbox
            } else {
                // Leave room for the circular outer halo stroke so edges are never sliced flat!
                let halo_pad = (colors.stroke_width as i32) + 2;
                layout_box.expand(halo_pad, halo_pad, w, h)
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

            let changed = draw_fitted_lines(
                &mut out,
                font,
                &layout.lines,
                layout.font_size,
                layout.line_height,
                layout.line_spacing,
                layout.total_height,
                anchor_cx,
                anchor_cy,
                layout.line_centers_x.as_deref(),
                layout_box,
                TextAlign::Center,
                colors.text_rgb,
                colors.stroke_width,
                colors.stroke_rgb,
                clip_box,
                clip_mask,
            );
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
                italic: is_italic_style,
                editor_alignment: "center".to_string(),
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

/// Choose ONE unified pro-scanlation font per dialogue group (never mixes fonts inside 1 bubble):
/// - `Display` (`BarlowCondensed-ExtraBold`): floating commentary/titles/intros over artwork,
///   episode headers, dramatic callouts (`"SI KUDA LIAR DARI DISTRIK 0"`, `EPISODE 1: ...`).
/// - `Narration` (`Barlow-Bold`): rectangular narration caption boxes (`solidity >= 0.90`)
///   and `TO BE CONTINUED / BERSAMBUNG!`.
/// - `BoldItalic` (`CC Wild Words Bold Italic`): loud shouts, battle yells, intense exclamations (`!!`, `?!`, short yell `!`).
/// - `Italic` (`CC Wild Words Italic`): inner thoughts / contemplative monologues (`...`).
/// - `Roman` (`CC Wild Words Roman`): standard comic speech dialogue.
fn choose_bubble_font_style(group: &DialogueGroup, surface: &SurfaceRegion) -> FontStyle {
    let src_up = group.text.trim().to_ascii_uppercase();
    let tl_trim = group.translation.trim();
    let tl_up = tl_trim.to_ascii_uppercase();

    // 1. "TO BE CONTINUED!" / "BERSAMBUNG!" editorial footer
    if src_up.contains("TO BE CONTINUED") || tl_up.contains("BERSAMBUNG") {
        return FontStyle::Narration;
    }

    // 2. Episode title / location / dramatic floating display text over artwork
    let is_episode_or_banner = src_up.starts_with("EPISODE ")
        || tl_up.starts_with("EPISODE ")
        || src_up.starts_with("CHAPTER ")
        || tl_up.starts_with("CHAPTER ")
        || src_up.starts_with("PROLOGUE");
    if is_episode_or_banner {
        return FontStyle::Display;
    }
    if matches!(surface.kind, SurfaceKind::Artwork | SurfaceKind::OrnateFrame) {
        return FontStyle::Display;
    }

    // 3. Clean rectangular narration box (enclosed high-solidity box, not an oval speech bubble)
    if surface.is_enclosed {
        if let Some(ref mask) = surface.interior_mask {
            let ib = surface.interior_bbox;
            let area = (ib.width.max(1) as usize) * (ib.height.max(1) as usize);
            if mask.len() == area && area >= 2500 {
                let filled = mask.iter().filter(|&&v| v > 0).count();
                let solidity = filled as f32 / area as f32;
                let has_speech_punct = tl_trim.contains('?') || tl_trim.contains('!');
                if solidity >= 0.91 && !has_speech_punct {
                    return FontStyle::Narration;
                }
            }
        }
    }

    // 4. High-energy action shouts / yelling exclamations
    let char_len = tl_trim.chars().count();
    let is_intense_shout = tl_trim.contains("!!")
        || tl_trim.contains("?!")
        || tl_trim.contains("!?")
        || (char_len <= 32
            && (tl_trim.ends_with('!') || tl_trim.ends_with('—') || tl_trim.ends_with('-'))
            && (src_up.ends_with('!') || src_up.ends_with('—') || src_up.ends_with('-')));
    if is_intense_shout {
        return FontStyle::BoldItalic;
    }

    // 5. Inner thoughts / monologues (trailing/leading ellipsis without loud shouting)
    let is_contemplative_thought = !tl_trim.contains('!')
        && (tl_trim.starts_with("...")
            || tl_trim.ends_with("...")
            || tl_trim.ends_with("…")
            || (!surface.is_enclosed && src_up.ends_with("..")));
    if is_contemplative_thought && char_len >= 12 {
        return FontStyle::Italic;
    }

    FontStyle::Roman
}

/// Expand an unenclosed dialogue group's `bbox` cautiously without crossing into sibling dialogue
/// boxes (6px gap) or dark bubble outlines on light surfaces. Artwork display boxes get slightly
/// more headroom (+22px X, +12px Y) so condensed headlines & halos fit cleanly.
fn safe_unenclosed_layout_box(
    reference: &RgbImage,
    group: &DialogueGroup,
    all_groups: &[DialogueGroup],
    surface: &SurfaceRegion,
) -> BBox {
    let (w, h) = reference.dimensions();
    let base = group.bbox.clamp(w, h);
    let check_dark_border = !surface.is_dark && surface.safe_for_flat_fill;
    let is_artwork = matches!(surface.kind, SurfaceKind::Artwork | SurfaceKind::OrnateFrame);
    let max_pad_x = if is_artwork { 22 } else { 14 };
    let max_pad_y = if is_artwork { 12 } else { 8 };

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

    for _ in 0..max_pad_x {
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
    for _ in 0..max_pad_x {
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
    for _ in 0..max_pad_y {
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
    for _ in 0..max_pad_y {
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
    fn chooses_pro_font_style_per_bubble_role() {
        let font_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        let engine = TypesetEngine::load(TypesetConfig {
            font_roman: font_path,
            ..Default::default()
        })
        .unwrap();
        assert!(engine.font_italic.is_some());
        assert!(engine.font_bold_italic.is_some());
        assert!(engine.font_display.is_some());
        assert!(engine.font_narration.is_some());

        let mk_group = |src: &str, tl: &str| DialogueGroup {
            id: "b1".into(),
            text: src.into(),
            translation: tl.into(),
            bbox: BBox::new(0, 0, 200, 80),
            region_ids: vec![],
            region_bboxes: vec![],
            confidence: 0.99,
            is_promo: false,
            is_sfx: false,
        };
        let oval_surface = SurfaceRegion {
            group_id: "b1".into(),
            kind: SurfaceKind::FlatLightBubble,
            fill_rgb: [255, 255, 255],
            is_dark: false,
            is_enclosed: true,
            safe_for_flat_fill: true,
            eligible_for_lama: false,
            interior_bbox: BBox::new(0, 0, 200, 120),
            interior_mask: None,
        };
        let art_surface = SurfaceRegion {
            kind: SurfaceKind::Artwork,
            is_enclosed: false,
            safe_for_flat_fill: false,
            eligible_for_lama: true,
            ..oval_surface.clone()
        };
        let rect_surface = SurfaceRegion {
            interior_bbox: BBox::new(0, 0, 200, 80),
            interior_mask: Some(vec![255u8; 200 * 80]),
            ..oval_surface.clone()
        };

        assert_eq!(
            choose_bubble_font_style(&mk_group("THE WILD HORSE OF DISTRICT 0", "Si Kuda Liar dari Distrik 0"), &art_surface),
            FontStyle::Display
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("EPISODE 1 WILD HORSE", "Episode 1 Kuda Liar"), &oval_surface),
            FontStyle::Display
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("TO BE CONTINUED!", "Bersambung!"), &oval_surface),
            FontStyle::Narration
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("TO REACH THE TOP.", "Untuk mencapai puncak."), &rect_surface),
            FontStyle::Narration
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("YOU SON OF A—", "Dasar keparat—"), &oval_surface),
            FontStyle::BoldItalic
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("WHAT THE...?!", "Apa-apaan ini?!"), &oval_surface),
            FontStyle::BoldItalic
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("THERE'S NO MISTAKE...", "Nggak salah lagi..."), &oval_surface),
            FontStyle::Italic
        );
        assert_eq!(
            choose_bubble_font_style(&mk_group("I KNOW.", "Aku tahu."), &oval_surface),
            FontStyle::Roman
        );
    }
}
