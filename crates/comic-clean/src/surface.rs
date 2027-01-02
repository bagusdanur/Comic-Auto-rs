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

    partition_shared_bubble_regions(groups, &mut regions);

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
    let interior_white = sample_interior_white_fraction(img, bbox);

    // 0. Try enclosed tinted/gray UI chat bubble FIRST (e.g. light-gray RGB ~231 chat bubble
    //    sitting on a pure-white #FFFFFF phone screen, or pastel KakaoTalk/iMessage/WhatsApp bubble).
    //    Because `grow_enclosed_light_bubble` accepts min_ch >= 215, it would otherwise flood
    //    right out of a gray chat bubble into the entire white phone screen!
    if (165.0..=244.0).contains(&fill_luma) && border_std <= 28.0 {
        if let Some((interior_bbox, mask)) = grow_enclosed_tinted_bubble(img, bbox, fill_rgb) {
            return SurfaceRegion {
                group_id: group.id.clone(),
                kind: SurfaceKind::FlatLightBubble,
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

    // Try enclosed light bubble flood-fill next.
    // Note: when OCR bbox sits right against a black bubble border (e.g. diagonal hexagon tip
    // or jagged shout spike), `border_std` exceeds 36 even though the bubble interior is pure white
    // (`interior_white >= 0.48`). Always attempt bounded flood-fill in that case too!
    if (fill_luma >= 188.0 && border_std <= 36.0) || interior_white >= 0.48 {
        if let Some((interior_bbox, mask)) = grow_enclosed_light_bubble(img, bbox) {
            let is_pure_white_interior = interior_white >= 0.55;
            let is_gradient = !is_pure_white_interior && (border_std > 14.0 || fill_luma < 235.0);
            let bubble_fill = if is_pure_white_interior {
                [255, 255, 255]
            } else {
                fill_rgb
            };
            return SurfaceRegion {
                group_id: group.id.clone(),
                kind: if is_gradient {
                    SurfaceKind::GradientBubble
                } else {
                    SurfaceKind::FlatLightBubble
                },
                fill_rgb: bubble_fill,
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
    // HOWEVER, if the text genuinely straddles a panel border (one horizontal edge sits on a
    // pure-white gutter while the opposite edge extends INTO dark/colored panel artwork),
    // never flat-fill it — route to Artwork so MI-GAN/LaMa erases only the letters and
    // preserves the panel border & dark artwork seamlessly.
    let straddles_panel_border = box_straddles_light_and_dark_panel(img, bbox);
    let ring_inliers = sample_border_inlier_fraction(img, bbox, fill_rgb, 28.0);
    let ring_white = sample_border_inlier_fraction(img, bbox, [255, 255, 255], 36.0);
    let is_white_gutter_narration =
        !straddles_panel_border && interior_white >= 0.52 && ring_white >= 0.48;
    if !straddles_panel_border
        && (border_std <= 14.0
            || is_white_gutter_narration
            || (fill_luma >= 225.0 && ring_inliers >= 0.82)
            || (fill_luma <= 45.0 && ring_inliers >= 0.85))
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

/// Enclosed tinted/gray UI chat bubble flood-fill (e.g. `#E7E6EB` gray chat pill on a `#FFFFFF`
/// phone screen, or pastel yellow/green/blue chat bubble). Uses tight color matching (`+-12` per
/// channel around `seed_rgb`) so it stops strictly at the rounded chat bubble boundary and NEVER
/// leaks out onto the surrounding phone screen or header icons.
fn grow_enclosed_tinted_bubble(
    img: &RgbImage,
    bbox: BBox,
    seed_rgb: [u8; 3],
) -> Option<(BBox, Vec<u8>)> {
    let (img_w, img_h) = img.dimensions();
    let pad_x = (bbox.width).clamp(120, 260);
    let pad_y = (bbox.height * 2).clamp(90, 180);
    let crop_box = bbox.expand(pad_x, pad_y, img_w, img_h);
    if crop_box.width < 16 || crop_box.height < 16 {
        return None;
    }

    let (sr, sg, sb) = (seed_rgb[0] as i32, seed_rgb[1] as i32, seed_rgb[2] as i32);
    let pred = |r: u8, g: u8, b: u8| -> bool {
        (r as i32 - sr).abs() <= 12 && (g as i32 - sg).abs() <= 12 && (b as i32 - sb).abs() <= 12
    };
    let (mask, count, touches_edge) = flood_fill_around_bbox(img, crop_box, bbox, pred);
    if count < 400 || touches_edge {
        return None;
    }
    let (tight_bbox, tight_mask) = crop_mask_to_tight_bbox(crop_box, &mask)?;
    let tight_area = (tight_bbox.width.max(1) as f64) * (tight_bbox.height.max(1) as f64);
    let solidity = count as f64 / tight_area;
    if tight_bbox.width < bbox.width + 12
        || tight_bbox.height < bbox.height + 10
        || tight_bbox.height > bbox.height * 4 + 100
        || tight_bbox.width > 460
        || solidity < 0.56
        || mask_bbox_coverage(tight_bbox, &tight_mask, bbox) < 0.72
    {
        return None;
    }
    // Verify the bubble actually sits on a contrasting backdrop outside its perimeter
    // (e.g. brighter white phone screen around a gray chat pill), not inside a slightly noisy wall.
    let mut outside_contrast = 0usize;
    let mut outside_total = 0usize;
    let mw = tight_bbox.width as usize;
    let mh = tight_bbox.height as usize;
    for ly in (0..mh).step_by(3) {
        for lx in (0..mw).step_by(3) {
            if tight_mask[ly * mw + lx] == 0 {
                continue;
            }
            let on_edge = lx == 0
                || ly == 0
                || lx + 1 >= mw
                || ly + 1 >= mh
                || tight_mask[ly * mw + (lx - 1)] == 0
                || tight_mask[ly * mw + (lx + 1)] == 0
                || tight_mask[(ly - 1) * mw + lx] == 0
                || tight_mask[(ly + 1) * mw + lx] == 0;
            if !on_edge {
                continue;
            }
            let gx = tight_bbox.x + lx as i32;
            let gy = tight_bbox.y + ly as i32;
            for (dx, dy) in [(-6, 0), (6, 0), (0, -6), (0, 6)] {
                let nx = gx + dx;
                let ny = gy + dy;
                if nx < 0 || ny < 0 || nx >= img_w as i32 || ny >= img_h as i32 {
                    continue;
                }
                let nlx = nx - tight_bbox.x;
                let nly = ny - tight_bbox.y;
                let inside = nlx >= 0
                    && nly >= 0
                    && (nlx as usize) < mw
                    && (nly as usize) < mh
                    && tight_mask[(nly as usize) * mw + (nlx as usize)] > 0;
                if inside {
                    continue;
                }
                let p = img.get_pixel(nx as u32, ny as u32);
                let d = (p[0] as i32 - sr).abs()
                    + (p[1] as i32 - sg).abs()
                    + (p[2] as i32 - sb).abs();
                outside_total += 1;
                if d >= 38 {
                    outside_contrast += 1;
                }
            }
        }
    }
    if outside_total < 16 || outside_contrast * 100 < outside_total * 60 {
        return None;
    }
    Some((tight_bbox, tight_mask))
}

/// Enclosed light bubble growth matching `enclosed_bubble.py` rules:
/// 1. Strict pass: `min(R,G,B) >= 215 && peak_to_peak <= 35`
/// 2. Guarded gradient expansion: `min(R,G,B) >= 188 && peak_to_peak <= 62`
///    Aborts expansion if it touches crop boundary OR exceeds `1.8 * strict_area`.
/// 3. Rejects thin white text halos sitting on colored artwork (e.g. outlined SFX/side-notes)
///    so `typeset_page` never hard-clips Indonesian text to the English word silhouette.
fn grow_enclosed_light_bubble(img: &RgbImage, bbox: BBox) -> Option<(BBox, Vec<u8>)> {
    let (img_w, img_h) = img.dimensions();
    let pad_x = (bbox.width * 2).clamp(340, 560);
    let pad_y = (bbox.height * 4).clamp(440, 680);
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
    // Diagonal connected double-bubbles have lower rectangular solidity (~0.35-0.45) than single ovals
    let min_solidity = if tight_bbox.width >= bbox.width + 80 && tight_bbox.height >= bbox.height + 80 {
        0.34
    } else {
        0.42
    };
    if solidity < min_solidity {
        return None;
    }
    // Verify the hole-filled mask covers the bulk of the OCR text bbox (allows rectangular OCR
    // corners to slightly clip diagonal/spiky bubble borders while still rejecting Swiss-cheese halos).
    if mask_bbox_coverage(tight_bbox, &tight_mask, bbox) < 0.72 {
        return None;
    }
    // Reject huge off-center background board/wall flood-fills (e.g. `COFFEE` or `BEVERAGE`
    // heading sitting at the very top/bottom edge of a tall beige cafe menu board, where the
    // flooded board is >12x text area and its vertical center drifts >2.5x text height + 35px away).
    if (chosen_count as f64) > text_area * 12.0
        && tight_bbox.height > bbox.height * 6
        && tight_bbox.height > 200
        && (tight_bbox.center_y() - bbox.center_y()).abs() > (bbox.height as f64) * 2.5 + 35.0
    {
        return None;
    }
    // Reject porous sunburst/flash bubble flood-fills that leak through hairline radial spokes
    // into an adjacent white panel wall (ballooning >2.5x text width in BOTH left & right
    // directions while remaining pinned to the top or bottom edge, e.g. `SHE'S STILL REALLY QUIET.`).
    let left_margin = (bbox.x - tight_bbox.x).max(0);
    let right_margin = (tight_bbox.right() - bbox.right()).max(0);
    let top_margin = (bbox.y - tight_bbox.y).max(0);
    let bot_margin = (tight_bbox.bottom() - bbox.bottom()).max(0);
    if tight_bbox.width >= 360
        && tight_bbox.width * 10 > bbox.width * 25
        && left_margin >= 110
        && right_margin >= 110
        && ((top_margin <= 18 && bot_margin >= 55) || (bot_margin <= 18 && top_margin >= 55))
    {
        return None;
    }
    // Reject white-cloud / bright-sky flood-fill leaks (e.g. a translucent white caption strip
    // sitting over a bright white cloud surrounded by blue sky, where flood-fill balloons >10x
    // the text area into a >200px tall cloud with almost no dark bubble outline and bright colored sky outside).
    if (chosen_count as f64) > text_area * 10.0
        && tight_bbox.height > bbox.height * 5
        && tight_bbox.height > 200
    {
        let mw = tight_bbox.width as usize;
        let mh = tight_bbox.height as usize;
        let mut ext_total = 0usize;
        let mut ext_dark_outline = 0usize;
        let mut ext_bright_colored = 0usize;
        for ly in (0..mh).step_by(2) {
            for lx in (0..mw).step_by(2) {
                if tight_mask[ly * mw + lx] == 0 {
                    continue;
                }
                let on_edge = lx == 0
                    || ly == 0
                    || lx + 1 >= mw
                    || ly + 1 >= mh
                    || tight_mask[ly * mw + (lx - 1)] == 0
                    || tight_mask[ly * mw + (lx + 1)] == 0
                    || tight_mask[(ly - 1) * mw + lx] == 0
                    || tight_mask[(ly + 1) * mw + lx] == 0;
                if !on_edge {
                    continue;
                }
                let gx = tight_bbox.x + lx as i32;
                let gy = tight_bbox.y + ly as i32;
                for (dx, dy) in [(-14, 0), (14, 0), (0, -14), (0, 14)] {
                    let nx = gx + dx;
                    let ny = gy + dy;
                    if nx < 0 || ny < 0 || nx >= img_w as i32 || ny >= img_h as i32 {
                        continue;
                    }
                    let nlx = nx - tight_bbox.x;
                    let nly = ny - tight_bbox.y;
                    let inside = nlx >= 0
                        && nly >= 0
                        && (nlx as usize) < mw
                        && (nly as usize) < mh
                        && tight_mask[(nly as usize) * mw + (nlx as usize)] > 0;
                    if inside {
                        continue;
                    }
                    let p = img.get_pixel(nx as u32, ny as u32);
                    let min_c = p[0].min(p[1]).min(p[2]);
                    let max_c = p[0].max(p[1]).max(p[2]);
                    let luma = rgb_luma([p[0], p[1], p[2]]);
                    ext_total += 1;
                    if luma <= 115.0 {
                        ext_dark_outline += 1;
                    } else if luma >= 135.0 && max_c.saturating_sub(min_c) >= 42 {
                        ext_bright_colored += 1;
                    }
                }
            }
        }
        if ext_total >= 24
            && ext_dark_outline * 100 < ext_total * 18
            && ext_bright_colored * 100 >= ext_total * 22
        {
            return None;
        }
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
    let pad_x = (bbox.width * 2).clamp(280, 480);
    let pad_y = (bbox.height * 3).clamp(320, 560);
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
    let (img_w, img_h) = img.dimensions();
    let cw = crop_box.width as usize;
    let ch = crop_box.height as usize;
    let mut mask = vec![0u8; cw * ch];
    let mut queue = VecDeque::new();

    // Seed from the inner 50% core of `text_bbox` first so rectangular corners that poke slightly
    // past a diagonal/hexagonal/jagged bubble border NEVER seed outside into the panel background!
    let inset_x = (text_bbox.width / 4).min(24);
    let inset_y = (text_bbox.height / 4).min(18);
    let sx1 = (text_bbox.x + inset_x - crop_box.x).clamp(0, crop_box.width - 1) as usize;
    let sy1 = (text_bbox.y + inset_y - crop_box.y).clamp(0, crop_box.height - 1) as usize;
    let sx2 = (text_bbox.right() - inset_x - crop_box.x).clamp(sx1 as i32, crop_box.width - 1) as usize;
    let sy2 = (text_bbox.bottom() - inset_y - crop_box.y).clamp(sy1 as i32, crop_box.height - 1) as usize;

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
    // Fallback if a solid thick glyph covered the entire inner core
    if queue.is_empty() {
        let fx1 = (text_bbox.x - crop_box.x).clamp(0, crop_box.width - 1) as usize;
        let fy1 = (text_bbox.y - crop_box.y).clamp(0, crop_box.height - 1) as usize;
        let fx2 = (text_bbox.right() - crop_box.x).clamp(fx1 as i32, crop_box.width - 1) as usize;
        let fy2 = (text_bbox.bottom() - crop_box.y).clamp(fy1 as i32, crop_box.height - 1) as usize;
        for ly in fy1..=fy2 {
            for lx in fx1..=fx2 {
                let px =
                    img.get_pixel(crop_box.x as u32 + lx as u32, crop_box.y as u32 + ly as u32);
                if pred(px[0], px[1], px[2]) {
                    let idx = ly * cw + lx;
                    if mask[idx] == 0 {
                        mask[idx] = 255;
                        queue.push_back((lx, ly));
                    }
                }
            }
        }
    }

    let mut count = queue.len();
    let mut leaked_interior_y = false;
    let mut touched_img_top = false;
    let mut touched_img_bot = false;
    let mut top_edge_min_x = cw;
    let mut top_edge_max_x = 0usize;
    let mut bot_edge_min_x = cw;
    let mut bot_edge_max_x = 0usize;
    let mut touched_left = false;
    let mut touched_right = false;
    let mut leaked_interior_x = false;

    while let Some((cx, cy)) = queue.pop_front() {
        if cy == 0 {
            if crop_box.y == 0 {
                touched_img_top = true;
                top_edge_min_x = top_edge_min_x.min(cx);
                top_edge_max_x = top_edge_max_x.max(cx);
            } else {
                leaked_interior_y = true;
            }
        }
        if cy + 1 == ch {
            if crop_box.bottom() as u32 >= img_h {
                touched_img_bot = true;
                bot_edge_min_x = bot_edge_min_x.min(cx);
                bot_edge_max_x = bot_edge_max_x.max(cx);
            } else {
                leaked_interior_y = true;
            }
        }
        if cx == 0 {
            if crop_box.x == 0 {
                touched_left = true;
            } else {
                leaked_interior_x = true;
            }
        }
        if cx + 1 == cw {
            if crop_box.right() as u32 >= img_w {
                touched_right = true;
            } else {
                leaked_interior_x = true;
            }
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

    // Allow a speech bubble that is naturally clipped by ONE side edge (`x==0` XOR `x==img_w-1`)
    // OR ONE vertical strip seam (`y==0` XOR `y==img_h-1`, strictly narrower than 85% of page width
    // so full-width white gutters are still 100% rejected!), while rejecting any internal crop leaks.
    let seam_span_too_wide = (touched_img_top
        && (top_edge_max_x.saturating_sub(top_edge_min_x) + 1) * 100 >= (img_w as usize) * 85)
        || (touched_img_bot
            && (bot_edge_max_x.saturating_sub(bot_edge_min_x) + 1) * 100 >= (img_w as usize) * 85);
    let touches_edge = leaked_interior_y
        || leaked_interior_x
        || (touched_left && touched_right)
        || (touched_img_top && touched_img_bot)
        || seam_span_too_wide;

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

fn boxes_overlap(a: BBox, b: BBox) -> bool {
    let ix1 = a.x.max(b.x);
    let iy1 = a.y.max(b.y);
    let ix2 = a.right().min(b.right());
    let iy2 = a.bottom().min(b.bottom());
    ix2 > ix1 && iy2 > iy1
}

/// Squared Euclidean distance from point `(px, py)` to the closest point inside/on `bbox`
/// (0.0 if `(px, py)` lies inside `bbox`).
fn dist_to_bbox(px: i32, py: i32, b: BBox) -> f32 {
    let dx = if px < b.x {
        (b.x - px) as f32
    } else if px >= b.right() {
        (px - b.right() + 1) as f32
    } else {
        0.0
    };
    let dy = if py < b.y {
        (b.y - py) as f32
    } else if py >= b.bottom() {
        (py - b.bottom() + 1) as f32
    } else {
        0.0
    };
    (dx * dx + dy * dy).sqrt()
}

/// Keep only the connected component(s) of `mask` reachable from active pixels inside `seed_bbox`
/// so carving or partitioning never leaves detached stray islands on the far side of a sibling.
fn keep_component_touching_bbox(mask_bbox: BBox, mask: &mut [u8], seed_bbox: BBox) {
    let mw = mask_bbox.width.max(0) as usize;
    let mh = mask_bbox.height.max(0) as usize;
    if mw == 0 || mh == 0 || mask.len() != mw * mh {
        return;
    }
    let sx1 = (seed_bbox.x - mask_bbox.x).clamp(0, mw as i32 - 1) as usize;
    let sy1 = (seed_bbox.y - mask_bbox.y).clamp(0, mh as i32 - 1) as usize;
    let sx2 = (seed_bbox.right() - 1 - mask_bbox.x).clamp(0, mw as i32 - 1) as usize;
    let sy2 = (seed_bbox.bottom() - 1 - mask_bbox.y).clamp(0, mh as i32 - 1) as usize;
    let mut visited = vec![false; mw * mh];
    let mut queue = VecDeque::new();
    for y in sy1..=sy2 {
        for x in sx1..=sx2 {
            let idx = y * mw + x;
            if mask[idx] > 0 && !visited[idx] {
                visited[idx] = true;
                queue.push_back((x, y));
            }
        }
    }
    if queue.is_empty() {
        return;
    }
    while let Some((cx, cy)) = queue.pop_front() {
        for (nx, ny) in [
            (cx.wrapping_sub(1), cy),
            (cx + 1, cy),
            (cx, cy.wrapping_sub(1)),
            (cx, cy + 1),
        ] {
            if nx < mw && ny < mh {
                let nidx = ny * mw + nx;
                if mask[nidx] > 0 && !visited[nidx] {
                    visited[nidx] = true;
                    queue.push_back((nx, ny));
                }
            }
        }
    }
    for i in 0..(mw * mh) {
        if !visited[i] {
            mask[i] = 0;
        }
    }
}

/// Prevent sibling dialogue groups sharing a connected double-bubble (or a multi-paragraph bubble,
/// or a side-note sitting inside another bubble's interior) from overlapping when typeset:
/// 1. When two or more enclosed regions share overlapping `interior_mask`s (e.g. connected double
///    bubbles or 2-paragraph hexagonal bubbles), partition pixels by nearest distance to each
///    group's OCR `bbox` with a 6px clearance gap along the Voronoi boundary.
/// 2. When a non-enclosed sibling group sits inside an enclosed region's `interior_bbox`
///    (e.g. `Hahaha` sitting above `Makanya...` inside the same oval), carve the sibling's
///    expanded box out of the enclosed mask so typeset lines never collide.
fn partition_shared_bubble_regions(groups: &[DialogueGroup], regions: &mut [SurfaceRegion]) {
    let n = groups.len().min(regions.len());
    if n < 2 {
        return;
    }

    // Snapshot original enclosed masks so partitioning is symmetric across sibling pairs
    let orig_masks: Vec<Option<(BBox, Vec<u8>)>> = regions[..n]
        .iter()
        .map(|r| {
            if r.is_enclosed {
                r.interior_mask.as_ref().map(|m| (r.interior_bbox, m.clone()))
            } else {
                None
            }
        })
        .collect();

    for i in 0..n {
        if groups[i].is_promo {
            continue;
        }
        let Some((ib, mut mask)) = orig_masks[i].clone() else {
            continue;
        };
        let mw = ib.width.max(0) as usize;
        let mh = ib.height.max(0) as usize;
        if mw == 0 || mh == 0 || mask.len() != mw * mh {
            continue;
        }

        // Collect all other non-promo groups whose enclosed mask or bbox overlaps `ib`
        let mut enclosed_siblings: Vec<BBox> = Vec::new();
        let mut unenclosed_siblings: Vec<BBox> = Vec::new();
        for j in 0..n {
            if i == j || groups[j].is_promo {
                continue;
            }
            if let Some((jb, _)) = &orig_masks[j] {
                if boxes_overlap(ib, *jb) {
                    enclosed_siblings.push(groups[j].bbox);
                }
            } else {
                let expanded_sib = BBox::new(
                    groups[j].bbox.x - 8,
                    groups[j].bbox.y - 8,
                    groups[j].bbox.width + 16,
                    groups[j].bbox.height + 16,
                );
                if boxes_overlap(ib, expanded_sib) && !boxes_overlap(groups[i].bbox, groups[j].bbox) {
                    unenclosed_siblings.push(groups[j].bbox);
                }
            }
        }

        if enclosed_siblings.is_empty() && unenclosed_siblings.is_empty() {
            continue;
        }

        let mut modified = false;
        let self_bbox = groups[i].bbox;

        // Pass 1: Voronoi partition against BOTH enclosed and unenclosed siblings (with 3px
        // half-gap -> 6px total gap) so diagonal connected double-lobe bubbles where one lobe
        // fell back to non-enclosed (e.g. `WELL...` + `HAHA...`) still cleanly split the lower
        // lobe off from `self`'s `interior_mask` instead of dragging `self`'s text onto the neck!
        for ly in 0..mh {
            let gy = ib.y + ly as i32;
            for lx in 0..mw {
                let idx = ly * mw + lx;
                if mask[idx] == 0 {
                    continue;
                }
                let gx = ib.x + lx as i32;
                let d_self = dist_to_bbox(gx, gy, self_bbox);
                let mut closer_to_sibling = false;
                for sb in enclosed_siblings.iter().chain(unenclosed_siblings.iter()) {
                    let d_other = dist_to_bbox(gx, gy, *sb);
                    if d_other < d_self + 3.0 && d_self > 0.0 {
                        closer_to_sibling = true;
                        break;
                    }
                }
                if closer_to_sibling {
                    mask[idx] = 0;
                    modified = true;
                }
            }
        }

        // Pass 2: Carve out non-enclosed siblings (+10px X, +8px Y clearance).
        // When a sibling sits strictly above or below `self_bbox` with horizontal overlap
        // (e.g. `Hahaha` sitting above `Makanya...` inside the same bubble), trim the full
        // horizontal band above/below the sibling so no top/bottom "horns" pull typeset lines into it.
        for sb in &unenclosed_siblings {
            let horiz_overlap =
                sb.right().min(self_bbox.right()) > sb.x.max(self_bbox.x);
            let (cx1, cy1, cx2, cy2) = if horiz_overlap && sb.bottom() <= self_bbox.y + 4 {
                (0usize, 0usize, mw, (sb.bottom() + 8 - ib.y).clamp(0, mh as i32) as usize)
            } else if horiz_overlap && sb.y >= self_bbox.bottom() - 4 {
                (0usize, (sb.y - 8 - ib.y).clamp(0, mh as i32) as usize, mw, mh)
            } else {
                (
                    (sb.x - 10 - ib.x).clamp(0, mw as i32) as usize,
                    (sb.y - 8 - ib.y).clamp(0, mh as i32) as usize,
                    (sb.right() + 10 - ib.x).clamp(0, mw as i32) as usize,
                    (sb.bottom() + 8 - ib.y).clamp(0, mh as i32) as usize,
                )
            };
            for ly in cy1..cy2 {
                for lx in cx1..cx2 {
                    let idx = ly * mw + lx;
                    if mask[idx] > 0 {
                        mask[idx] = 0;
                        modified = true;
                    }
                }
            }
        }

        if modified {
            keep_component_touching_bbox(ib, &mut mask, self_bbox);
            if let Some((tight_bbox, tight_mask)) = crop_mask_to_tight_bbox(ib, &mask) {
                if mask_bbox_coverage(tight_bbox, &tight_mask, self_bbox) >= 0.55 {
                    regions[i].interior_bbox = tight_bbox;
                    regions[i].interior_mask = Some(tight_mask);
                }
            }
        }
    }
}

/// Returns `true` when `bbox` straddles a panel border between a pure-white gutter and dark/colored
/// panel artwork (one horizontal edge is bright white while the opposite horizontal edge AND the
/// left/right outside flanks along that end of `bbox` sit on dark/colored panel artwork — immune
/// to thick white halos around handwritten letters sitting inside the dark panel!).
fn box_straddles_light_and_dark_panel(img: &RgbImage, bbox: BBox) -> bool {
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 || bbox.width < 16 || bbox.height < 20 {
        return false;
    }
    let sx1 = bbox.x.clamp(0, w as i32 - 1) as u32;
    let sx2 = bbox.right().clamp(sx1 as i32 + 1, w as i32) as u32;
    let sample_row = |y: i32| -> (f32, f32) {
        let sy = y.clamp(0, h as i32 - 1) as u32;
        let mut lumas = Vec::with_capacity((sx2 - sx1) as usize);
        let mut dark = 0usize;
        for x in sx1..sx2 {
            let p = img.get_pixel(x, sy);
            let l = rgb_luma([p[0], p[1], p[2]]);
            lumas.push(l);
            if l < 185.0 {
                dark += 1;
            }
        }
        if lumas.is_empty() {
            return (255.0, 0.0);
        }
        lumas.sort_by(|a, b| a.total_cmp(b));
        (lumas[lumas.len() / 2], dark as f32 / lumas.len() as f32)
    };
    let sample_flanks = |y1: i32, y2: i32| -> (f32, f32) {
        let fy1 = y1.clamp(0, h as i32 - 1) as u32;
        let fy2 = y2.clamp(fy1 as i32 + 1, h as i32) as u32;
        let mut xs = Vec::with_capacity(4);
        for dx in [5i32, 7] {
            if bbox.x >= dx {
                xs.push((bbox.x - dx) as u32);
            }
            if bbox.right() + dx < w as i32 {
                xs.push((bbox.right() + dx) as u32);
            }
        }
        if xs.is_empty() {
            return (255.0, 0.0);
        }
        let mut lumas = Vec::with_capacity((fy2 - fy1) as usize * xs.len());
        let mut dark = 0usize;
        for y in fy1..fy2 {
            for &x in &xs {
                let p = img.get_pixel(x, y);
                let l = rgb_luma([p[0], p[1], p[2]]);
                lumas.push(l);
                if l < 185.0 {
                    dark += 1;
                }
            }
        }
        if lumas.is_empty() {
            return (255.0, 0.0);
        }
        lumas.sort_by(|a, b| a.total_cmp(b));
        (lumas[lumas.len() / 2], dark as f32 / lumas.len() as f32)
    };

    let (top_out_l, top_out_dark) = sample_row(bbox.y - 3);
    let (bot_out_l, bot_out_dark) = sample_row(bbox.bottom() + 3);
    let flank_h = (bbox.height / 4).clamp(10, 24);
    let (bot_flank_l, bot_flank_dark) = sample_flanks(bbox.bottom() - flank_h, bbox.bottom());
    let (top_flank_l, top_flank_dark) = sample_flanks(bbox.y, bbox.y + flank_h);

    let top_white_bot_dark = top_out_l >= 230.0
        && top_out_dark <= 0.15
        && bot_out_l < 190.0
        && bot_out_dark >= 0.55
        && bot_flank_l < 190.0
        && bot_flank_dark >= 0.55;
    let bot_white_top_dark = bot_out_l >= 230.0
        && bot_out_dark <= 0.15
        && top_out_l < 190.0
        && top_out_dark >= 0.55
        && top_flank_l < 190.0
        && top_flank_dark >= 0.55;
    top_white_bot_dark || bot_white_top_dark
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

    #[test]
    fn partitions_double_bubble_lobes_without_overlap() {
        // Two connected circular white lobes on a dark background (classic double-bubble)
        let mut img = RgbImage::from_pixel(520, 420, Rgb([70, 70, 80]));
        for y in 0..420i32 {
            for x in 0..520i32 {
                let d1 = ((x - 160) * (x - 160) + (y - 140) * (y - 140)) as f32;
                let d2 = ((x - 340) * (x - 340) + (y - 260) * (y - 260)) as f32;
                let in_lobe1 = d1 <= 110.0 * 110.0;
                let in_lobe2 = d2 <= 115.0 * 115.0;
                let in_neck = x >= 200 && x <= 300 && y >= 170 && y <= 230;
                if in_lobe1 || in_lobe2 || in_neck {
                    img.put_pixel(x as u32, y as u32, Rgb([252, 252, 252]));
                }
            }
        }
        let g1 = DialogueGroup {
            id: "b1".into(),
            text: "MIDDLE SCHOOLERS!".into(),
            translation: "ANAK SMP!".into(),
            bbox: BBox::new(105, 110, 110, 60),
            region_ids: vec!["r1".into()],
            region_bboxes: vec![BBox::new(105, 110, 110, 60)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let g2 = DialogueGroup {
            id: "b2".into(),
            text: "WHOSE KID ARE YOU?!".into(),
            translation: "KAMU ANAK SIAPA?!".into(),
            bbox: BBox::new(280, 230, 120, 65),
            region_ids: vec!["r2".into()],
            region_bboxes: vec![BBox::new(280, 230, 120, 65)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let map = analyze_surfaces(&img, &[g1, g2]);
        assert!(map.regions[0].is_enclosed);
        assert!(map.regions[1].is_enclosed);
        // Lobe 1's partitioned interior must NOT reach into lobe 2's text box, and vice versa
        assert!(!boxes_overlap(map.regions[0].interior_bbox, BBox::new(280, 230, 120, 65)));
        assert!(!boxes_overlap(map.regions[1].interior_bbox, BBox::new(105, 110, 110, 60)));
    }

    #[test]
    fn carves_non_enclosed_sibling_out_of_enclosed_bubble() {
        // Large oval bubble with main text at bottom and a non-enclosed laugh SFX at top edge
        let mut img = RgbImage::from_pixel(360, 360, Rgb([80, 80, 80]));
        for y in 30..330 {
            for x in 40..320 {
                img.put_pixel(x, y, Rgb([250, 250, 250]));
            }
        }
        let g_sfx = DialogueGroup {
            id: "b-sfx".into(),
            text: "Hahaha".into(),
            translation: "Hahaha".into(),
            bbox: BBox::new(120, 45, 90, 28),
            region_ids: vec!["r1".into()],
            region_bboxes: vec![BBox::new(120, 45, 90, 28)],
            confidence: 0.95,
            is_promo: false,
            is_sfx: false,
        };
        let g_main = DialogueGroup {
            id: "b-main".into(),
            text: "Makanya dia nggak bilang.".into(),
            translation: "Makanya dia nggak bilang.".into(),
            bbox: BBox::new(80, 120, 190, 140),
            region_ids: vec!["r2".into()],
            region_bboxes: vec![BBox::new(80, 120, 190, 140)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let mut regions = vec![
            SurfaceRegion {
                group_id: "b-sfx".into(),
                kind: SurfaceKind::FlatLightBubble,
                fill_rgb: [250, 250, 250],
                is_dark: false,
                is_enclosed: false,
                safe_for_flat_fill: true,
                eligible_for_lama: false,
                interior_bbox: g_sfx.bbox.expand(6, 6, 360, 360),
                interior_mask: None,
            },
            classify_group_surface(&img, &g_main),
        ];
        partition_shared_bubble_regions(&[g_sfx.clone(), g_main], &mut regions);
        assert!(regions[1].is_enclosed);
        // Main bubble's interior mask must now start BELOW g_sfx's bottom + clearance (45 + 28 + 8 = 81)
        assert!(
            regions[1].interior_bbox.y >= 73,
            "expected carved top y >= 73, got {}",
            regions[1].interior_bbox.y
        );
    }

    #[test]
    fn rejects_white_cloud_in_blue_sky_leak() {
        // Reproduces My Experience ch.1 strip 008 sky panel: blue sky with a tall white cloud
        // behind a translucent white horizontal caption strip (`...I LIKED THEM ALL.`).
        let mut img = RgbImage::from_pixel(500, 500, Rgb([75, 176, 242])); // bright blue sky
        // Tall white cloud from y=40..420, x=80..440
        for y in 40..420 {
            for x in 80..440 {
                img.put_pixel(x, y, Rgb([238, 246, 255]));
            }
        }
        let text_box = BBox::new(160, 290, 193, 20);
        // Must reject the 380px tall cloud leak instead of treating the entire cloud as a speech bubble
        assert!(
            grow_enclosed_light_bubble(&img, text_box).is_none(),
            "white cloud surrounded by bright blue sky must NOT be classified as enclosed bubble"
        );
    }

    #[test]
    fn encloses_gray_chat_bubble_on_white_phone_screen_without_leaking() {
        // Reproduces My Experience ch.1 strip 005: gray chat bubble (231,230,235) sitting on
        // a pure white (255,255,255) phone screen. Must enclose ONLY the gray chat pill (~280x96),
        // NEVER leaking out onto the white phone screen!
        let mut img = RgbImage::from_pixel(600, 400, Rgb([255, 255, 255]));
        for y in 160..256 {
            for x in 80..360 {
                img.put_pixel(x, y, Rgb([231, 230, 235]));
            }
        }
        let g = DialogueGroup {
            id: "chat-1".into(),
            text: "Thanks for walking me home today. Take care~".into(),
            translation: "Makasih udah antar aku pulang hari ini. Hati-hati ya~".into(),
            bbox: BBox::new(110, 185, 211, 46),
            region_ids: vec!["r1".into()],
            region_bboxes: vec![BBox::new(110, 185, 211, 46)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let surf = classify_group_surface(&img, &g);
        assert!(surf.is_enclosed, "gray chat bubble must be enclosed");
        assert!(
            surf.interior_bbox.width <= 290 && surf.interior_bbox.height <= 105,
            "gray chat bubble must NOT leak onto white phone screen: {:?}",
            surf.interior_bbox
        );
        assert_eq!(surf.fill_rgb, [231, 230, 235]);
    }

    #[test]
    fn rejects_off_center_cafe_menu_board_flood() {
        // Reproduces My Experience ch.1 strip 008 cafe menu: `COFFEE` (80x20) at top edge
        // of a tall beige menu board (190x340). Must NOT classify the whole menu board as a bubble!
        let mut img = RgbImage::from_pixel(400, 500, Rgb([40, 40, 40]));
        for y in 60..400 {
            for x in 100..290 {
                img.put_pixel(x, y, Rgb([241, 242, 248]));
            }
        }
        let coffee_box = BBox::new(115, 74, 80, 20);
        assert!(
            grow_enclosed_light_bubble(&img, coffee_box).is_none(),
            "off-center heading on tall menu board must NOT flood as an enclosed speech bubble"
        );
    }

    #[test]
    fn ch5_sunburst_leak_double_lobe_voronoi_and_panel_straddle() {
        // Case 2b: Porous sunburst flash bubble (`SHE'S STILL REALLY QUIET.`) leaking into white panel wall
        let mut sunburst = RgbImage::from_pixel(600, 320, Rgb([40, 40, 40]));
        for y in 40..217u32 {
            for x in 20..511u32 {
                sunburst.put_pixel(x, y, Rgb([250, 250, 250]));
            }
        }
        let quiet_box = BBox::new(177, 50, 146, 83);
        assert!(
            grow_enclosed_light_bubble(&sunburst, quiet_box).is_none(),
            "asymmetric wide porous sunburst leak must be rejected"
        );

        // Case 2a: Diagonal double-lobe bubble where upper lobe (`WELL...`) is enclosed and
        // lower-right lobe (`HAHA...`) is unenclosed: Voronoi partition must split off the lower lobe!
        let mut dbl = RgbImage::from_pixel(460, 460, Rgb([40, 40, 40]));
        // Upper-left lobe (60..240, 40..220) connected via neck to lower-right lobe (180..360, 180..360)
        for y in 40..220u32 {
            for x in 60..240u32 {
                dbl.put_pixel(x, y, Rgb([252, 252, 252]));
            }
        }
        for y in 180..360u32 {
            for x in 180..360u32 {
                dbl.put_pixel(x, y, Rgb([252, 252, 252]));
            }
        }
        let g_upper = DialogueGroup {
            id: "b1".into(),
            text: "WELL...".into(),
            translation: "YAH...".into(),
            bbox: BBox::new(100, 110, 98, 32),
            region_ids: vec!["r1".into()],
            region_bboxes: vec![BBox::new(100, 110, 98, 32)],
            confidence: 0.95,
            is_promo: false,
            is_sfx: false,
        };
        let g_lower = DialogueGroup {
            id: "b2".into(),
            text: "HAHA...".into(),
            translation: "HAHA...".into(),
            bbox: BBox::new(225, 250, 88, 28),
            region_ids: vec!["r2".into()],
            region_bboxes: vec![BBox::new(225, 250, 88, 28)],
            confidence: 0.95,
            is_promo: false,
            is_sfx: false,
        };
        let r_upper = classify_group_surface(&dbl, &g_upper);
        let mut r_lower = classify_group_surface(&dbl, &g_lower);
        // Simulate lower lobe failing enclosed flood-fill (enc=false) just like Ch. 5 strip 006!
        r_lower.is_enclosed = false;
        r_lower.interior_mask = None;
        assert!(r_upper.is_enclosed);
        let mut regions = vec![r_upper, r_lower];
        partition_shared_bubble_regions(&[g_upper, g_lower], &mut regions);
        assert!(
            regions[0].interior_bbox.bottom() <= 235,
            "upper lobe must be split cleanly from unenclosed lower lobe: {:?}",
            regions[0].interior_bbox
        );

        // Case 5: Text straddling pure-white top gutter and dark night panel bottom -> Artwork (NOT FlatLightBubble!)
        // Paint thick white letter-halo inside the lower dark-panel rows (`y=155..193`) to mirror
        // real `much about it.` white-outlined handwritten text on Ch. 5 strip 005!
        let mut straddle = RgbImage::from_pixel(300, 260, Rgb([254, 254, 254]));
        for y in 150..260u32 {
            for x in 0..300u32 {
                straddle.put_pixel(x, y, Rgb([55, 68, 88]));
            }
        }
        for y in 155..193u32 {
            for x in 55..210u32 {
                straddle.put_pixel(x, y, Rgb([250, 250, 250]));
            }
        }
        let g_straddle = DialogueGroup {
            id: "b3".into(),
            text: "I was only curious, so don't worry too much about it.".into(),
            translation: "Aku cuma penasaran, jadi nggak usah terlalu dipikirin.".into(),
            bbox: BBox::new(50, 53, 165, 140),
            region_ids: vec!["r3".into()],
            region_bboxes: vec![BBox::new(50, 53, 165, 140)],
            confidence: 0.96,
            is_promo: false,
            is_sfx: false,
        };
        let surf_straddle = classify_group_surface(&straddle, &g_straddle);
        assert_eq!(surf_straddle.kind, SurfaceKind::Artwork);
        assert!(!surf_straddle.safe_for_flat_fill);
        assert!(surf_straddle.eligible_for_lama);

        // Seam-clipped top-edge white bubble (bounded horizontally inside black background, clipped at y=0)
        let mut seam_img = RgbImage::from_pixel(720, 400, Rgb([0, 0, 0]));
        for y in 0..220u32 {
            for x in 220..680u32 {
                seam_img.put_pixel(x, y, Rgb([255, 255, 255]));
            }
        }
        let g_seam = DialogueGroup {
            id: "b-seam".into(),
            text: "IT'S NORMAL FOR A TEACHER".into(),
            translation: "WAJAR GURU".into(),
            bbox: BBox::new(298, 21, 320, 120),
            region_ids: vec!["rs".into()],
            region_bboxes: vec![BBox::new(298, 21, 320, 120)],
            confidence: 0.98,
            is_promo: false,
            is_sfx: false,
        };
        let surf_seam = classify_group_surface(&seam_img, &g_seam);
        assert!(surf_seam.is_enclosed, "top-seam clipped bounded white bubble must be enclosed");
        assert_eq!(surf_seam.interior_bbox.y, 0);
    }
}
