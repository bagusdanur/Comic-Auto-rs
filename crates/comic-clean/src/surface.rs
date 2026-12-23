use comic_core::{BBox, DialogueGroup, SurfaceKind, SurfaceMap, SurfaceRegion};
use image::RgbImage;
use std::collections::VecDeque;

/// Analyze each dialogue group's background surface and extract bounded interior masks.
/// Ports key production rules from `quality_pipeline_v2.py` & `enclosed_bubble.py`:
/// - Strict light interior (`min_ch >= 215`) + guarded gradient growth (`min_ch >= 188 && p2p <= 62`)
///   which aborts if growth touches crop edge or exceeds `1.8x` strict area (never leaks over bubble outline!)
/// - Dark/gradient spiky bubbles via grayscale luminance (`luma <= 85`, commit `653e93a`)
/// - Artwork classification when surround color variance is high -> eligible for LaMa ONNX
pub fn analyze_surfaces(img: &RgbImage, groups: &[DialogueGroup]) -> SurfaceMap {
    let (w, h) = img.dimensions();
    let mut regions = Vec::with_capacity(groups.len());

    for group in groups {
        if group.is_promo {
            regions.push(SurfaceRegion {
                group_id: group.id.clone(),
                kind: SurfaceKind::SourceCredit,
                fill_rgb: sample_border_median_rgb(img, group.bbox),
                is_dark: false,
                is_enclosed: false,
                safe_for_flat_fill: false,
                eligible_for_lama: false,
                interior_bbox: group.bbox.clamp(w, h),
                interior_mask: None,
            });
            continue;
        }

        let region = classify_group_surface(img, group);
        regions.push(region);
    }

    SurfaceMap {
        width: w,
        height: h,
        regions,
    }
}

fn classify_group_surface(img: &RgbImage, group: &DialogueGroup) -> SurfaceRegion {
    let (w, h) = img.dimensions();
    let bbox = group.bbox.clamp(w, h);
    let fill_rgb = sample_border_median_rgb(img, bbox);
    let fill_luma = rgb_luma(fill_rgb);
    let border_std = sample_border_luma_std(img, bbox);

    // Try enclosed light bubble flood-fill first
    if fill_luma >= 188.0 && border_std <= 36.0 {
        if let Some((interior_bbox, mask)) = grow_enclosed_light_bubble(img, bbox) {
            let is_gradient = border_std > 14.0 || fill_luma < 235.0;
            return SurfaceRegion {
                group_id: group.id.clone(),
                kind: if is_gradient {
                    SurfaceKind::GradientBubble
                } else {
                    SurfaceKind::FlatLightBubble
                },
                fill_rgb,
                is_dark: false,
                is_enclosed: true,
                safe_for_flat_fill: true,
                eligible_for_lama: false,
                interior_bbox,
                interior_mask: Some(mask),
            };
        }
    }

    // Try enclosed dark / dark-red / purple / navy spiky bubble via luminance (commit `653e93a`)
    if fill_luma <= 85.0 && border_std <= 38.0 {
        if let Some((interior_bbox, mask)) = grow_enclosed_dark_bubble(img, bbox, fill_luma) {
            return SurfaceRegion {
                group_id: group.id.clone(),
                kind: SurfaceKind::FlatDarkBubble,
                fill_rgb,
                is_dark: true,
                is_enclosed: true,
                safe_for_flat_fill: true,
                eligible_for_lama: false,
                interior_bbox,
                interior_mask: Some(mask),
            };
        }
    }

    // Flat non-enclosed uniform panel/caption/white-gutter narration box:
    // Use both standard deviation, outlier-tolerant ring inlier ratio, and interior pure-white
    // fraction so wide 1-line white-gutter narration touching a panel border on 1 edge does NOT
    // fall into LaMa!
    let ring_inliers = sample_border_inlier_fraction(img, bbox, fill_rgb, 28.0);
    let interior_white = sample_interior_white_fraction(img, bbox);
    let ring_white = sample_border_inlier_fraction(img, bbox, [255, 255, 255], 36.0);
    let is_white_gutter_narration = interior_white >= 0.52 && ring_white >= 0.48;
    if border_std <= 14.0
        || is_white_gutter_narration
        || (fill_luma >= 225.0 && ring_inliers >= 0.82)
        || (fill_luma <= 45.0 && ring_inliers >= 0.85)
    {
        let final_fill = if is_white_gutter_narration && fill_luma < 235.0 {
            [255, 255, 255]
        } else {
            fill_rgb
        };
        let is_dark = rgb_luma(final_fill) < 110.0;
        let pad_box = bbox.expand(6, 6, w, h);
        return SurfaceRegion {
            group_id: group.id.clone(),
            kind: if is_dark {
                SurfaceKind::FlatDarkBubble
            } else {
                SurfaceKind::FlatLightBubble
            },
            fill_rgb: final_fill,
            is_dark,
            is_enclosed: false,
            safe_for_flat_fill: true,
            eligible_for_lama: false,
            interior_bbox: pad_box,
            interior_mask: None,
        };
    }

    // Complex artwork background -> eligible for LaMa ONNX inpainting
    SurfaceRegion {
        group_id: group.id.clone(),
        kind: SurfaceKind::Artwork,
        fill_rgb,
        is_dark: fill_luma < 120.0,
        is_enclosed: false,
        safe_for_flat_fill: false,
        eligible_for_lama: true,
        interior_bbox: bbox.expand(8, 8, w, h),
        interior_mask: None,
    }
}

/// Enclosed light bubble growth matching `enclosed_bubble.py` rules:
/// 1. Strict pass: `min(R,G,B) >= 215 && peak_to_peak <= 35`
/// 2. Guarded gradient expansion: `min(R,G,B) >= 188 && peak_to_peak <= 62`
///    Aborts expansion if it touches crop boundary OR exceeds `1.8 * strict_area`.
/// 3. Rejects thin white text halos sitting on colored artwork (e.g. outlined SFX/side-notes)
///    so `typeset_page` never hard-clips Indonesian text to the English word silhouette.
fn grow_enclosed_light_bubble(img: &RgbImage, bbox: BBox) -> Option<(BBox, Vec<u8>)> {
    let (img_w, img_h) = img.dimensions();
    let pad_x = (bbox.width).clamp(96, 220);
    let pad_y = (bbox.height).clamp(110, 280);
    let crop_box = bbox.expand(pad_x, pad_y, img_w, img_h);
    let cw = crop_box.width as usize;
    let ch = crop_box.height as usize;
    if cw < 12 || ch < 12 {
        return None;
    }

    let strict_pred = |r: u8, g: u8, b: u8| -> bool {
        let min_c = r.min(g).min(b);
        let max_c = r.max(g).max(b);
        min_c >= 215 && (max_c - min_c) <= 35
    };
    let loose_pred = |r: u8, g: u8, b: u8| -> bool {
        let min_c = r.min(g).min(b);
        let max_c = r.max(g).max(b);
        min_c >= 188 && (max_c - min_c) <= 62
    };

    let (strict_mask, strict_count, strict_touches_edge) =
        flood_fill_around_bbox(img, crop_box, bbox, strict_pred);
    if strict_count < 40 || strict_touches_edge {
        return None;
    }

    let (loose_mask, loose_count, loose_touches_edge) =
        flood_fill_around_bbox(img, crop_box, bbox, loose_pred);

    // Production guard (`enclosed_bubble.py:36-39`): reject gradient growth if it leaks
    // to crop edge or balloons wildly; allow up to 3.2x for genuine smooth gray-vignette ovals
    // (where strict >=215 only catches the bright center while loose >=188 captures the whole oval).
    let loose_solidity = if !loose_touches_edge && loose_count >= strict_count {
        crop_mask_to_tight_bbox(crop_box, &loose_mask)
            .map(|(tb, _)| loose_count as f64 / ((tb.width.max(1) as f64) * (tb.height.max(1) as f64)))
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let loose_ratio_limit = if loose_solidity >= 0.56 { 3.2 } else { 1.8 };
    let (chosen_mask, chosen_count) = if !loose_touches_edge
        && loose_count >= strict_count
        && (loose_count as f64) <= (strict_count as f64) * loose_ratio_limit
    {
        (loose_mask, loose_count)
    } else {
        (strict_mask, strict_count)
    };

    let (tight_bbox, tight_mask) = crop_mask_to_tight_bbox(crop_box, &chosen_mask)?;
    // Reject tight white text halos or Swiss-cheese fragmented masks on gray-vignette ovals:
    // a real enclosed bubble extends cleanly beyond the text box with solid interior coverage.
    let text_area = (bbox.width.max(1) as f64) * (bbox.height.max(1) as f64);
    let tight_area = (tight_bbox.width.max(1) as f64) * (tight_bbox.height.max(1) as f64);
    let solidity = chosen_count as f64 / tight_area;
    let has_bubble_margin = tight_bbox.width >= bbox.width + 18 && tight_bbox.height >= bbox.height + 16;
    if !has_bubble_margin && (chosen_count as f64) < text_area * 1.45 {
        return None;
    }
    if solidity < 0.42 {
        return None;
    }
    // Verify the hole-filled mask covers almost the entire OCR text bbox (prevents letter-shaped
    // Swiss-cheese cutouts when hard_clip stencils typeset text onto a gray-vignette oval).
    if mask_bbox_coverage(tight_bbox, &tight_mask, bbox) < 0.88 {
        return None;
    }
    Some((tight_bbox, tight_mask))
}

/// Fraction of pixels inside `target` that are non-zero in `(mask_bbox, mask)`.
fn mask_bbox_coverage(mask_bbox: BBox, mask: &[u8], target: BBox) -> f64 {
    let mw = mask_bbox.width.max(1) as usize;
    let mh = mask_bbox.height.max(1) as usize;
    if mask.len() != mw * mh {
        return 0.0;
    }
    let mut total = 0usize;
    let mut covered = 0usize;
    for y in target.y..target.bottom() {
        for x in target.x..target.right() {
            total += 1;
            let lx = x - mask_bbox.x;
            let ly = y - mask_bbox.y;
            if lx >= 0 && ly >= 0 && (lx as usize) < mw && (ly as usize) < mh {
                if mask[(ly as usize) * mw + (lx as usize)] > 0 {
                    covered += 1;
                }
            }
        }
    }
    if total == 0 {
        0.0
    } else {
        covered as f64 / total as f64
    }
}

/// Enclosed dark bubble growth using grayscale luminance (handles dark-red/purple/navy spiky bubbles).
fn grow_enclosed_dark_bubble(
    img: &RgbImage,
    bbox: BBox,
    seed_luma: f32,
) -> Option<(BBox, Vec<u8>)> {
    let (img_w, img_h) = img.dimensions();
    let pad_x = (bbox.width).clamp(96, 220);
    let pad_y = (bbox.height).clamp(110, 260);
    let crop_box = bbox.expand(pad_x, pad_y, img_w, img_h);
    if crop_box.width < 12 || crop_box.height < 12 {
        return None;
    }

    let max_luma = (seed_luma + 38.0).min(105.0);
    let (mask, count, touches_edge) = flood_fill_around_bbox(img, crop_box, bbox, |r, g, b| {
        rgb_luma([r, g, b]) <= max_luma
    });
    if count < 40 || touches_edge {
        return None;
    }
    let (tight_bbox, tight_mask) = crop_mask_to_tight_bbox(crop_box, &mask)?;
    if mask_bbox_coverage(tight_bbox, &tight_mask, bbox) < 0.88 {
        return None;
    }
    Some((tight_bbox, tight_mask))
}

fn flood_fill_around_bbox<F>(
    img: &RgbImage,
    crop_box: BBox,
    text_bbox: BBox,
    pred: F,
) -> (Vec<u8>, usize, bool)
where
    F: Fn(u8, u8, u8) -> bool,
{
    let cw = crop_box.width as usize;
    let ch = crop_box.height as usize;
    let mut mask = vec![0u8; cw * ch];
    let mut queue = VecDeque::new();

    // Seed from pixels inside and around `text_bbox` that satisfy `pred` (background pixels between letters)
    let sx1 = (text_bbox.x - crop_box.x - 2).clamp(0, crop_box.width - 1) as usize;
    let sy1 = (text_bbox.y - crop_box.y - 2).clamp(0, crop_box.height - 1) as usize;
    let sx2 = (text_bbox.right() - crop_box.x + 2).clamp(0, crop_box.width - 1) as usize;
    let sy2 = (text_bbox.bottom() - crop_box.y + 2).clamp(0, crop_box.height - 1) as usize;

    for ly in sy1..=sy2 {
        for lx in sx1..=sx2 {
            let px = img.get_pixel(crop_box.x as u32 + lx as u32, crop_box.y as u32 + ly as u32);
            if pred(px[0], px[1], px[2]) {
                let idx = ly * cw + lx;
                if mask[idx] == 0 {
                    mask[idx] = 255;
                    queue.push_back((lx, ly));
                }
            }
        }
    }

    let mut count = queue.len();
    let mut touches_edge = false;

    while let Some((cx, cy)) = queue.pop_front() {
        if cx == 0 || cy == 0 || cx + 1 == cw || cy + 1 == ch {
            touches_edge = true;
        }
        for (nx, ny) in [
            (cx.wrapping_sub(1), cy),
            (cx + 1, cy),
            (cx, cy.wrapping_sub(1)),
            (cx, cy + 1),
        ] {
            if nx < cw && ny < ch {
                let nidx = ny * cw + nx;
                if mask[nidx] == 0 {
                    let px =
                        img.get_pixel(crop_box.x as u32 + nx as u32, crop_box.y as u32 + ny as u32);
                    if pred(px[0], px[1], px[2]) {
                        mask[nidx] = 255;
                        count += 1;
                        queue.push_back((nx, ny));
                    }
                }
            }
        }
    }

    // Fill interior holes (where the dark/light text glyphs sat inside the bubble!)
    // Any pixel NOT reachable from crop outer border in the inverted mask belongs to the bubble interior.
    let mut exterior = vec![false; cw * ch];
    let mut ext_q = VecDeque::new();
    for x in 0..cw {
        for y in [0, ch - 1] {
            let idx = y * cw + x;
            if mask[idx] == 0 && !exterior[idx] {
                exterior[idx] = true;
                ext_q.push_back((x, y));
            }
        }
    }
    for y in 0..ch {
        for x in [0, cw - 1] {
            let idx = y * cw + x;
            if mask[idx] == 0 && !exterior[idx] {
                exterior[idx] = true;
                ext_q.push_back((x, y));
            }
        }
    }
    while let Some((cx, cy)) = ext_q.pop_front() {
        for (nx, ny) in [
            (cx.wrapping_sub(1), cy),
            (cx + 1, cy),
            (cx, cy.wrapping_sub(1)),
            (cx, cy + 1),
        ] {
            if nx < cw && ny < ch {
                let nidx = ny * cw + nx;
                if !exterior[nidx] && mask[nidx] == 0 {
                    exterior[nidx] = true;
                    ext_q.push_back((nx, ny));
                }
            }
        }
    }
    for i in 0..(cw * ch) {
        if !exterior[i] && mask[i] == 0 {
            mask[i] = 255;
            count += 1;
        }
    }

    (mask, count, touches_edge)
}

fn crop_mask_to_tight_bbox(crop_box: BBox, mask: &[u8]) -> Option<(BBox, Vec<u8>)> {
    let cw = crop_box.width as usize;
    let ch = crop_box.height as usize;
    let (mut min_x, mut max_x) = (cw, 0usize);
    let (mut min_y, mut max_y) = (ch, 0usize);
    for y in 0..ch {
        for x in 0..cw {
            if mask[y * cw + x] > 0 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let tw = max_x - min_x + 1;
    let th = max_y - min_y + 1;
    let mut tight = vec![0u8; tw * th];
    for y in 0..th {
        for x in 0..tw {
            tight[y * tw + x] = mask[(min_y + y) * cw + (min_x + x)];
        }
    }
    Some((
        BBox::new(
            crop_box.x + min_x as i32,
            crop_box.y + min_y as i32,
            tw as i32,
            th as i32,
        ),
        tight,
    ))
}

pub fn rgb_luma(rgb: [u8; 3]) -> f32 {
    0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32
}

pub fn sample_border_median_rgb(img: &RgbImage, bbox: BBox) -> [u8; 3] {
    let (w, h) = img.dimensions();
    let ring = bbox.expand(4, 4, w, h);
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();

    for x in (ring.x as u32)..(ring.right() as u32).min(w) {
        for y in [ring.y as u32, (ring.bottom() - 1).max(0) as u32] {
            if y < h {
                let p = img.get_pixel(x, y);
                rs.push(p[0]);
                gs.push(p[1]);
                bs.push(p[2]);
            }
        }
    }
    for y in (ring.y as u32)..(ring.bottom() as u32).min(h) {
        for x in [ring.x as u32, (ring.right() - 1).max(0) as u32] {
            if x < w {
                let p = img.get_pixel(x, y);
                rs.push(p[0]);
                gs.push(p[1]);
                bs.push(p[2]);
            }
        }
    }
    if rs.is_empty() {
        return [255, 255, 255];
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid], gs[mid], bs[mid]]
}

fn sample_border_luma_std(img: &RgbImage, bbox: BBox) -> f32 {
    let (w, h) = img.dimensions();
    let ring = bbox.expand(4, 4, w, h);
    let mut lumas = Vec::new();
    for x in (ring.x as u32)..(ring.right() as u32).min(w) {
        for y in [ring.y as u32, (ring.bottom() - 1).max(0) as u32] {
            if y < h {
                let p = img.get_pixel(x, y);
                lumas.push(rgb_luma([p[0], p[1], p[2]]));
            }
        }
    }
    for y in (ring.y as u32)..(ring.bottom() as u32).min(h) {
        for x in [ring.x as u32, (ring.right() - 1).max(0) as u32] {
            if x < w {
                let p = img.get_pixel(x, y);
                lumas.push(rgb_luma([p[0], p[1], p[2]]));
            }
        }
    }
    if lumas.is_empty() {
        return 0.0;
    }
    let mean = lumas.iter().sum::<f32>() / lumas.len() as f32;
    let var = lumas
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f32>()
        / lumas.len() as f32;
    var.sqrt()
}

fn sample_border_inlier_fraction(img: &RgbImage, bbox: BBox, fill: [u8; 3], max_dist: f32) -> f32 {
    let (w, h) = img.dimensions();
    let ring = bbox.expand(4, 4, w, h);
    let mut total = 0usize;
    let mut inliers = 0usize;
    let mut check = |x: u32, y: u32| {
        if x < w && y < h {
            total += 1;
            let p = img.get_pixel(x, y);
            let dist = ((p[0] as i32 - fill[0] as i32).abs()
                + (p[1] as i32 - fill[1] as i32).abs()
                + (p[2] as i32 - fill[2] as i32).abs()) as f32;
            if dist <= max_dist {
                inliers += 1;
            }
        }
    };
    for x in (ring.x as u32)..(ring.right() as u32).min(w) {
        check(x, ring.y as u32);
        check(x, (ring.bottom() - 1).max(0) as u32);
    }
    for y in (ring.y as u32)..(ring.bottom() as u32).min(h) {
        check(ring.x as u32, y);
        check((ring.right() - 1).max(0) as u32, y);
    }
    if total == 0 {
        return 0.0;
    }
    inliers as f32 / total as f32
}

fn sample_interior_white_fraction(img: &RgbImage, bbox: BBox) -> f32 {
    let (w, h) = img.dimensions();
    let b = bbox.clamp(w, h);
    let mut total = 0usize;
    let mut white = 0usize;
    for y in ((b.y as u32)..(b.bottom() as u32)).step_by(2) {
        for x in ((b.x as u32)..(b.right() as u32)).step_by(2) {
            total += 1;
            let p = img.get_pixel(x, y);
            let min_c = p[0].min(p[1]).min(p[2]);
            let max_c = p[0].max(p[1]).max(p[2]);
            if min_c >= 232 && (max_c - min_c) <= 22 {
                white += 1;
            }
        }
    }
    if total == 0 {
        return 0.0;
    }
    white as f32 / total as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn detects_enclosed_white_bubble_without_leaking() {
        // Gray panel background with a black-outlined white speech bubble containing black text
        let mut img = RgbImage::from_pixel(300, 300, Rgb([100, 100, 100]));
        for y in 60..220 {
            for x in 50..250 {
                let on_border = x <= 53 || x >= 246 || y <= 63 || y >= 216;
                img.put_pixel(
                    x,
                    y,
                    if on_border { Rgb([10, 10, 10]) } else { Rgb([250, 250, 250]) },
                );
            }
        }
        // Fake text strokes inside bubble
        for y in 120..150 {
            for x in 100..200 {
                if (x + y) % 5 == 0 {
                    img.put_pixel(x, y, Rgb([15, 15, 15]));
                }
            }
        }
        let group = DialogueGroup {
            id: "bubble-001".into(),
            text: "HELLO".into(),
            translation: "HALO".into(),
            bbox: BBox::new(98, 118, 104, 34),
            region_ids: vec!["ocr-1".into()],
            region_bboxes: vec![BBox::new(98, 118, 104, 34)],
            confidence: 0.96,
            is_promo: false,
            is_sfx: false,
        };
        let map = analyze_surfaces(&img, &[group]);
        assert_eq!(map.regions.len(), 1);
        let r = &map.regions[0];
        assert_eq!(r.kind, SurfaceKind::FlatLightBubble);
        assert!(r.is_enclosed);
        assert!(r.interior_bbox.x >= 54 && r.interior_bbox.right() <= 246);
    }

    #[test]
    fn detects_dark_purple_bubble() {
        let mut img = RgbImage::from_pixel(260, 260, Rgb([240, 240, 240]));
        for y in 40..200 {
            for x in 40..220 {
                img.put_pixel(x, y, Rgb([42, 24, 58])); // dark purple interior
            }
        }
        // White lettering inside dark bubble
        for y in 100..130 {
            for x in 80..180 {
                if x % 4 == 0 {
                    img.put_pixel(x, y, Rgb([248, 248, 248]));
                }
            }
        }
        let group = DialogueGroup {
            id: "bubble-001".into(),
            text: "DANGER".into(),
            translation: "BAHAYA".into(),
            bbox: BBox::new(78, 98, 104, 34),
            region_ids: vec!["ocr-1".into()],
            region_bboxes: vec![BBox::new(78, 98, 104, 34)],
            confidence: 0.95,
            is_promo: false,
            is_sfx: false,
        };
        let map = analyze_surfaces(&img, &[group]);
        assert_eq!(map.regions[0].kind, SurfaceKind::FlatDarkBubble);
        assert!(map.regions[0].is_dark);
    }

    #[test]
    fn rejects_thin_white_halo_on_colored_artwork() {
        // Textured cyan/beige panel artwork with black text surrounded only by a tight 3px white halo (NOT a speech bubble!)
        let mut img = RgbImage::from_pixel(300, 200, Rgb([130, 210, 215]));
        for y in 0..200 {
            for x in 0..300 {
                if (x / 18 + y / 18) % 2 == 0 {
                    img.put_pixel(x, y, Rgb([90, 165, 175]));
                }
            }
        }
        for y in 78..112 {
            for x in 88..212 {
                img.put_pixel(x, y, Rgb([250, 250, 250]));
            }
        }
        for y in 82..108 {
            for x in 92..208 {
                if (x + y) % 4 == 0 {
                    img.put_pixel(x, y, Rgb([15, 15, 15]));
                }
            }
        }
        let group = DialogueGroup {
            id: "bubble-halo".into(),
            text: "Sh-Should we?".into(),
            translation: "Ma-Mau main?".into(),
            bbox: BBox::new(90, 80, 120, 30),
            region_ids: vec!["o1".into()],
            region_bboxes: vec![BBox::new(90, 80, 120, 30)],
            confidence: 0.96,
            is_promo: false,
            is_sfx: false,
        };
        let map = analyze_surfaces(&img, &[group]);
        assert!(!map.regions[0].is_enclosed, "thin white text halo must NOT be enclosed bubble");
        assert_eq!(map.regions[0].kind, SurfaceKind::Artwork);
    }

    #[test]
    fn classifies_white_gutter_narration_near_panel_border_as_flat() {
        // Pure white gutter with a dark panel border just touching the top edge of bbox.expand(4,4)
        let mut img = RgbImage::from_pixel(600, 200, Rgb([255, 255, 255]));
        for y in 0..42 {
            for x in 0..600 {
                img.put_pixel(x, y, Rgb([20, 20, 20]));
            }
        }
        let group = DialogueGroup {
            id: "bubble-nar".into(),
            text: "OH RIGHT, THE HANDKERCHIEF.".into(),
            translation: "OH IYA. SAPUTANGANNYA.".into(),
            bbox: BBox::new(80, 44, 440, 40),
            region_ids: vec!["o1".into()],
            region_bboxes: vec![BBox::new(80, 44, 440, 40)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let map = analyze_surfaces(&img, &[group]);
        assert_eq!(map.regions[0].kind, SurfaceKind::FlatLightBubble);
        assert!(map.regions[0].safe_for_flat_fill);
        assert!(!map.regions[0].eligible_for_lama);
    }
}
