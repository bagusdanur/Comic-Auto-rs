use crate::surface::rgb_luma;
use comic_core::{BBox, SurfaceRegion};
use image::RgbImage;
use std::collections::VecDeque;

/// Reject thin elongated lines (bubble borders / panel outlines) from being treated as glyphs.
/// Requires stroke thickness <= 14px so wide white-outlined headline text (e.g. 600x47px title banners)
/// whose outlines fuse into one connected component is never misclassified as a thin panel border.
pub fn is_elongated_line(width: usize, height: usize) -> bool {
    (height <= 14 && width > (height * 9).max(14))
        || (width <= 14 && height > (width * 12).max(18))
}

/// Build a glyph-only binary mask (row-major `0` or `255`) within `work_box`.
/// Guarantees:
/// - Never blindly fills a rectangle across curved bubble outlines (`flat_glyph_fill_mask`).
/// - Filters out elongated outlines via `is_elongated_line`.
/// - Clips strictly inside the enclosed bubble interior mask when available.
/// - Applies configurable dilation (`dilation_px`: 2px for flat bubbles, 4px anti-barcode for inpainting).
pub fn build_glyph_mask(
    img: &RgbImage,
    work_box: BBox,
    region_bboxes: &[BBox],
    surface: &SurfaceRegion,
    dilation_px: usize,
) -> (Vec<u8>, usize) {
    build_glyph_mask_with_neural(img, work_box, region_bboxes, surface, dilation_px, None)
}

/// Variant of `build_glyph_mask` that incorporates an optional full-page neural pixel-level
/// text segmentation map (from Comic Text Detector `seg` head, values `0..255`).
/// - On complex artwork (`!safe_for_flat_fill`): uses neural glyph pixels (`>= 100`) when detected
///   inside the padded text lines, dramatically improving outline/gradient letter masking while
///   preserving surrounding artwork.
/// - On flat/gradient bubbles (`safe_for_flat_fill`): unions high-confidence neural glyph pixels
///   (`>= 120`) inside the OCR sub-boxes before applying border protection and interior-mask clipping.
pub fn build_glyph_mask_with_neural(
    img: &RgbImage,
    work_box: BBox,
    region_bboxes: &[BBox],
    surface: &SurfaceRegion,
    dilation_px: usize,
    neural_text_mask: Option<&image::GrayImage>,
) -> (Vec<u8>, usize) {
    build_glyph_mask_with_neural_and_siblings(
        img,
        work_box,
        work_box,
        region_bboxes,
        surface,
        dilation_px,
        neural_text_mask,
        &[],
    )
}

/// Full glyph-mask builder with sibling protection and enclosed-bubble clipped-glyph sweep.
/// When `surface.is_enclosed && surface.safe_for_flat_fill` and `surface.interior_mask` is
/// available, any contrasting ink strokes continuing out of `region_bboxes` into the eroded
/// bubble interior (e.g. tall spiky ascenders or punctuation clipped by PaddleOCR's detection
/// box) are swept into the glyph mask while strictly protecting bubble outlines and sibling boxes.
#[allow(clippy::too_many_arguments)]
pub fn build_glyph_mask_with_neural_and_siblings(
    img: &RgbImage,
    work_box: BBox,
    group_bbox: BBox,
    region_bboxes: &[BBox],
    surface: &SurfaceRegion,
    dilation_px: usize,
    neural_text_mask: Option<&image::GrayImage>,
    sibling_bboxes: &[BBox],
) -> (Vec<u8>, usize) {
    let w = work_box.width.max(0) as usize;
    let h = work_box.height.max(0) as usize;
    if w == 0 || h == 0 {
        return (Vec::new(), 0);
    }
    let fill = surface.fill_rgb;
    let fill_luma = rgb_luma(fill);

    // 1. Mark candidate ink pixels inside the OCR line sub-boxes
    let mut raw_ink = vec![0u8; w * h];
    let sub_boxes: Vec<BBox> = if region_bboxes.is_empty() {
        vec![work_box]
    } else {
        region_bboxes.to_vec()
    };

    // Check whether the neural text mask has meaningful glyph coverage for this group on artwork.
    let mut neural_only_artwork = false;
    if !surface.safe_for_flat_fill {
        if let Some(nmask) = neural_text_mask {
            let mut hits = 0usize;
            for sub in &sub_boxes {
                let sx1 = (sub.x - 5 - work_box.x).clamp(0, work_box.width) as usize;
                let sy1 = (sub.y - 5 - work_box.y).clamp(0, work_box.height) as usize;
                let sx2 = (sub.right() + 5 - work_box.x).clamp(0, work_box.width) as usize;
                let sy2 = (sub.bottom() + 5 - work_box.y).clamp(0, work_box.height) as usize;
                for ly in sy1..sy2 {
                    for lx in sx1..sx2 {
                        let gx = (work_box.x as usize + lx) as u32;
                        let gy = (work_box.y as usize + ly) as u32;
                        if gx < nmask.width() && gy < nmask.height() && nmask.get_pixel(gx, gy)[0] >= 100 {
                            raw_ink[ly * w + lx] = 255;
                            hits += 1;
                        }
                    }
                }
            }
            if hits >= 16 {
                neural_only_artwork = true;
            } else {
                raw_ink.fill(0);
            }
        }
    }

    if !neural_only_artwork {
        let pure_white_enclosed = surface.is_enclosed
            && surface.safe_for_flat_fill
            && !surface.is_dark
            && surface.kind == comic_core::SurfaceKind::FlatLightBubble
            && fill_luma >= 248.0;
        let sub_pad = if pure_white_enclosed {
            6
        } else if surface.safe_for_flat_fill {
            4
        } else {
            3
        };
        for sub in &sub_boxes {
            let sx1 = (sub.x - sub_pad - work_box.x).clamp(0, work_box.width) as usize;
            let sy1 = (sub.y - sub_pad - work_box.y).clamp(0, work_box.height) as usize;
            let sx2 = (sub.right() + sub_pad - work_box.x).clamp(0, work_box.width) as usize;
            let sy2 = (sub.bottom() + sub_pad - work_box.y).clamp(0, work_box.height) as usize;

            for ly in sy1..sy2 {
                for lx in sx1..sx2 {
                    let gx = (work_box.x as usize + lx) as u32;
                    let gy = (work_box.y as usize + ly) as u32;
                    if gx >= img.width() || gy >= img.height() {
                        continue;
                    }
                    let p = img.get_pixel(gx, gy);
                    let luma = rgb_luma([p[0], p[1], p[2]]);
                    let color_dist = ((p[0] as i32 - fill[0] as i32).abs()
                        + (p[1] as i32 - fill[1] as i32).abs()
                        + (p[2] as i32 - fill[2] as i32).abs()) as f32;

                    let is_ink = if surface.is_dark {
                        // White/bright/colored lettering on dark bubble
                        luma - fill_luma >= 26.0 || color_dist >= 72.0
                    } else if surface.kind == comic_core::SurfaceKind::GradientBubble {
                        // Dark letters AND bright white outlines/halos on tinted gradient bubbles
                        (fill_luma - luma).abs() >= 20.0 || color_dist >= 44.0
                    } else if pure_white_enclosed {
                        // Pure-white enclosed speech bubble: also sweep faint JPEG/WebP ringing
                        // around thick script/handwritten strokes (strictly clipped inside interior mask)
                        fill_luma - luma >= 10.0 || color_dist >= 28.0
                    } else if surface.safe_for_flat_fill {
                        // Dark/colored lettering + soft anti-aliased fringe on light bubble/gutter
                        fill_luma - luma >= 18.0 || color_dist >= 50.0
                    } else {
                        // Artwork text: contrast relative to local ring fill
                        (luma - fill_luma).abs() >= 28.0 || color_dist >= 72.0
                    };
                    if is_ink {
                        raw_ink[ly * w + lx] = 255;
                    }
                }
            }
        }
    }

    // 1b. Enclosed flat/gradient bubble clipped-glyph sweep:
    //     When PaddleOCR's detection box clips tall spiky ascenders, descenders, or punctuation
    //     inside an enclosed speech bubble, sweep those leftover strokes strictly inside the
    //     2px-eroded interior mask (excluding sibling bboxes) so zero ghost tips survive!
    if surface.is_enclosed && surface.safe_for_flat_fill {
        if let Some(ref inner) = surface.interior_mask {
            let eroded = project_eroded_interior_mask(
                work_box,
                surface.interior_bbox,
                inner,
                2,
                sibling_bboxes,
            );
            let mut extra_ink = vec![0u8; w * h];
            let near_box = BBox::new(
                group_bbox.x - 64,
                group_bbox.y - 64,
                group_bbox.width + 128,
                group_bbox.height + 128,
            );
            for ly in 0..h {
                let gy = work_box.y + ly as i32;
                for lx in 0..w {
                    let idx = ly * w + lx;
                    if eroded[idx] == 0 {
                        continue;
                    }
                    let gx = work_box.x + lx as i32;
                    if gx < 0 || gy < 0 || gx >= img.width() as i32 || gy >= img.height() as i32 {
                        continue;
                    }
                    let p = img.get_pixel(gx as u32, gy as u32);
                    let luma = rgb_luma([p[0], p[1], p[2]]);
                    let color_dist = ((p[0] as i32 - fill[0] as i32).abs()
                        + (p[1] as i32 - fill[1] as i32).abs()
                        + (p[2] as i32 - fill[2] as i32).abs()) as f32;
                    let is_ink = if surface.is_dark {
                        luma - fill_luma >= 28.0 || color_dist >= 76.0
                    } else if surface.kind == comic_core::SurfaceKind::GradientBubble {
                        (fill_luma - luma).abs() >= 24.0 || color_dist >= 52.0
                    } else {
                        fill_luma - luma >= 24.0 || color_dist >= 58.0
                    };
                    if is_ink {
                        extra_ink[idx] = 255;
                    }
                }
            }

            let mut sweep_vis = vec![false; w * h];
            let mut sweep_q = VecDeque::new();
            let mut sweep_comp = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    let idx = y * w + x;
                    if sweep_vis[idx] || (raw_ink[idx] == 0 && extra_ink[idx] == 0) {
                        continue;
                    }
                    sweep_vis[idx] = true;
                    sweep_q.push_back((x, y));
                    sweep_comp.clear();
                    let mut touches_raw = false;
                    let mut touches_eroded_wall = false;
                    let mut near_group = false;
                    let (mut min_x, mut max_x) = (x, x);
                    let (mut min_y, mut max_y) = (y, y);

                    while let Some((cx, cy)) = sweep_q.pop_front() {
                        let cidx = cy * w + cx;
                        sweep_comp.push((cx, cy));
                        if raw_ink[cidx] > 0 {
                            touches_raw = true;
                        }
                        min_x = min_x.min(cx);
                        max_x = max_x.max(cx);
                        min_y = min_y.min(cy);
                        max_y = max_y.max(cy);

                        let gx = work_box.x + cx as i32;
                        let gy = work_box.y + cy as i32;
                        if gx >= near_box.x
                            && gx < near_box.right()
                            && gy >= near_box.y
                            && gy < near_box.bottom()
                        {
                            near_group = true;
                        }

                        if eroded[cidx] > 0 {
                            let on_wall = cx == 0
                                || cy == 0
                                || cx + 1 >= w
                                || cy + 1 >= h
                                || eroded[cy * w + (cx - 1)] == 0
                                || eroded[cy * w + (cx + 1)] == 0
                                || eroded[(cy - 1) * w + cx] == 0
                                || eroded[(cy + 1) * w + cx] == 0;
                            if on_wall {
                                touches_eroded_wall = true;
                            }
                        }

                        for (nx, ny) in [
                            (cx.wrapping_sub(1), cy),
                            (cx + 1, cy),
                            (cx, cy.wrapping_sub(1)),
                            (cx, cy + 1),
                        ] {
                            if nx < w && ny < h {
                                let nidx = ny * w + nx;
                                if !sweep_vis[nidx] && (raw_ink[nidx] > 0 || extra_ink[nidx] > 0) {
                                    sweep_vis[nidx] = true;
                                    sweep_q.push_back((nx, ny));
                                }
                            }
                        }
                    }

                    let cw = max_x - min_x + 1;
                    let ch = max_y - min_y + 1;
                    if touches_raw
                        || (near_group
                            && !touches_eroded_wall
                            && !is_elongated_line(cw, ch)
                            && sweep_comp.len() >= 3)
                    {
                        for &(px, py) in &sweep_comp {
                            let pidx = py * w + px;
                            if eroded[pidx] > 0 {
                                raw_ink[pidx] = 255;
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Connected-component filter: drop elongated lines AND curved bubble outlines / panel borders
    //    that cross out of `work_box` and continue as external dark strokes.
    let mut visited = vec![false; w * h];
    let mut filtered = vec![0u8; w * h];
    let mut queue = VecDeque::new();
    let mut comp = Vec::new();
    let mut protected_border = vec![0u8; w * h];

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if visited[idx] || raw_ink[idx] == 0 {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));
            comp.clear();
            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);

            while let Some((cx, cy)) = queue.pop_front() {
                comp.push((cx, cy));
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
                    if nx < w && ny < h {
                        let nidx = ny * w + nx;
                        if !visited[nidx] && raw_ink[nidx] > 0 {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let cw = max_x - min_x + 1;
            let ch = max_y - min_y + 1;
            let touches_edge = min_x == 0 || max_x + 1 == w || min_y == 0 || max_y + 1 == h;
            let density = comp.len() as f32 / ((cw * ch).max(1) as f32);
            // Protect elongated lines ONLY when they touch the box edge or span >= 64px;
            // short thin strokes floating strictly inside a speech bubble (e.g. Korean `ㅡ`, `ㅣ`,
            // punctuation dashes) MUST be erased cleanly so zero black bars remain!
            let is_border_line =
                is_elongated_line(cw, ch) && (touches_edge || cw >= 64 || ch >= 64);
            let is_thin_or_hollow = density < 0.34 || ch <= 10 || cw <= 10;
            let is_curved_border = touches_edge
                && is_thin_or_hollow
                && (cw * 4 >= w * 3
                    || ch * 4 >= h * 3
                    || (cw.max(ch) >= 28
                        && density < 0.30
                        && continues_as_external_dark_line(img, work_box, &comp, w, h)));
            if is_border_line || is_curved_border {
                for &(px, py) in &comp {
                    protected_border[py * w + px] = 255;
                }
                continue;
            }
            for &(px, py) in &comp {
                filtered[py * w + px] = 255;
            }
        }
    }

    // 3. Dilate mask (e.g. 2-3px for flat cleanup, 4px anti-barcode for LaMa)
    let mut dilated = if dilation_px > 0 {
        dilate_square(&filtered, w, h, dilation_px)
    } else {
        filtered
    };

    // Never let glyph dilation chew into detected bubble arcs / panel border components!
    let protected_halo = dilate_square(&protected_border, w, h, 1);
    for i in 0..(w * h) {
        if protected_halo[i] > 0 {
            dilated[i] = 0;
        }
    }

    // 4. Hard-clip against enclosed bubble interior mask (if present) so bubble outlines remain untouched
    if let Some(ref inner) = surface.interior_mask {
        let ib = surface.interior_bbox;
        let iw = ib.width as usize;
        let ih = ib.height as usize;
        for ly in 0..h {
            let gy = work_box.y + ly as i32;
            for lx in 0..w {
                let gx = work_box.x + lx as i32;
                let inside = if gx >= ib.x && gx < ib.right() && gy >= ib.y && gy < ib.bottom() {
                    let ix = (gx - ib.x) as usize;
                    let iy = (gy - ib.y) as usize;
                    ix < iw && iy < ih && inner[iy * iw + ix] > 0
                } else {
                    false
                };
                if !inside {
                    dilated[ly * w + lx] = 0;
                }
            }
        }
    }

    let count = dilated.iter().filter(|&&v| v > 0).count();
    (dilated, count)
}

pub fn dilate_square(mask: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    if radius == 0 || w == 0 || h == 0 {
        return mask.to_vec();
    }
    // Separable horizontal then vertical max filter (O(w*h*radius) -> super fast!)
    let mut horiz = vec![0u8; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let x1 = x.saturating_sub(radius);
            let x2 = (x + radius).min(w - 1);
            let mut active = 0u8;
            for kx in x1..=x2 {
                if mask[row + kx] > 0 {
                    active = 255;
                    break;
                }
            }
            horiz[row + x] = active;
        }
    }
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        let y1 = y.saturating_sub(radius);
        let y2 = (y + radius).min(h - 1);
        for x in 0..w {
            let mut active = 0u8;
            for ky in y1..=y2 {
                if horiz[ky * w + x] > 0 {
                    active = 255;
                    break;
                }
            }
            out[y * w + x] = active;
        }
    }
    out
}

/// Check if a dark component touching the boundary of `work_box` continues as dark strokes
/// at least 6px outside `work_box` (characteristic of speech-bubble arcs / panel borders, not isolated glyphs).
fn continues_as_external_dark_line(
    img: &RgbImage,
    work_box: BBox,
    comp: &[(usize, usize)],
    w: usize,
    h: usize,
) -> bool {
    let (iw, ih) = (img.width() as i32, img.height() as i32);
    for &(lx, ly) in comp {
        let on_edge = lx == 0 || lx + 1 == w || ly == 0 || ly + 1 == h;
        if !on_edge {
            continue;
        }
        let gx = work_box.x + lx as i32;
        let gy = work_box.y + ly as i32;
        if gx < 0 || gy < 0 || gx >= iw || gy >= ih {
            continue;
        }
        let p0 = img.get_pixel(gx as u32, gy as u32);
        if rgb_luma([p0[0], p0[1], p0[2]]) > 110.0 {
            continue;
        }
        // Step outward from whichever boundary this pixel touches and count dark pixels in a 3px band
        let (dx, dy) = if lx == 0 {
            (-1, 0)
        } else if lx + 1 == w {
            (1, 0)
        } else if ly == 0 {
            (0, -1)
        } else {
            (0, 1)
        };
        let mut dark_steps = 0usize;
        for step in 1..=8 {
            let mut step_dark = false;
            for perp in -2..=2 {
                let nx = gx + dx * step + if dx == 0 { perp } else { 0 };
                let ny = gy + dy * step + if dy == 0 { perp } else { 0 };
                if nx >= 0 && ny >= 0 && nx < iw && ny < ih {
                    let np = img.get_pixel(nx as u32, ny as u32);
                    if rgb_luma([np[0], np[1], np[2]]) <= 105.0 {
                        step_dark = true;
                        break;
                    }
                }
            }
            if step_dark {
                dark_steps += 1;
            }
        }
        if dark_steps >= 5 {
            return true;
        }
    }
    false
}

/// Fast separable square erosion (`255` only if every pixel within `radius` is `> 0`, treating
/// out-of-bounds pixels as `0` so boundary edges shrink inward cleanly).
pub fn erode_square(mask: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    if radius == 0 || w == 0 || h == 0 {
        return mask.to_vec();
    }
    let mut horiz = vec![0u8; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if x < radius || x + radius >= w {
                continue;
            }
            let mut all_on = true;
            for kx in (x - radius)..=(x + radius) {
                if mask[row + kx] == 0 {
                    all_on = false;
                    break;
                }
            }
            if all_on {
                horiz[row + x] = 255;
            }
        }
    }
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        if y < radius || y + radius >= h {
            continue;
        }
        for x in 0..w {
            let mut all_on = true;
            for ky in (y - radius)..=(y + radius) {
                if horiz[ky * w + x] == 0 {
                    all_on = false;
                    break;
                }
            }
            if all_on {
                out[y * w + x] = 255;
            }
        }
    }
    out
}

/// Project an enclosed bubble's `interior_mask` into `work_box`, eroded inward by `erode_px`
/// and carved around all `sibling_bboxes` (+4px margin).
fn project_eroded_interior_mask(
    work_box: BBox,
    interior_bbox: BBox,
    interior_mask: &[u8],
    erode_px: usize,
    sibling_bboxes: &[BBox],
) -> Vec<u8> {
    let w = work_box.width.max(0) as usize;
    let h = work_box.height.max(0) as usize;
    let iw = interior_bbox.width.max(0) as usize;
    let ih = interior_bbox.height.max(0) as usize;
    if w == 0 || h == 0 || iw == 0 || ih == 0 || interior_mask.len() != iw * ih {
        return vec![0u8; w * h];
    }
    let eroded_src = erode_square(interior_mask, iw, ih, erode_px);
    let mut out = vec![0u8; w * h];
    for ly in 0..h {
        let gy = work_box.y + ly as i32;
        if gy < interior_bbox.y || gy >= interior_bbox.bottom() {
            continue;
        }
        let iy = (gy - interior_bbox.y) as usize;
        for lx in 0..w {
            let gx = work_box.x + lx as i32;
            if gx < interior_bbox.x || gx >= interior_bbox.right() {
                continue;
            }
            let ix = (gx - interior_bbox.x) as usize;
            if eroded_src[iy * iw + ix] == 0 {
                continue;
            }
            let in_sibling = sibling_bboxes.iter().any(|sb| {
                gx >= sb.x - 4 && gx < sb.right() + 4 && gy >= sb.y - 4 && gy < sb.bottom() + 4
            });
            if !in_sibling {
                out[ly * w + lx] = 255;
            }
        }
    }
    out
}

/// Post-clean Ghost Remnant QC for enclosed bubbles:
/// Scans the already-cleaned image strictly inside the 3px-eroded `surface.interior_mask`
/// (excluding `sibling_bboxes`, within `group_bbox.expand(64, 64)`). If any residual high-contrast
/// dark/light ink fragments (>= 4px, not touching the eroded edge, not elongated border lines)
/// survived cleaning, returns a 2px-dilated repair mask clipped strictly inside the 1px-eroded
/// bubble interior along with the detected ghost pixel count.
pub fn detect_enclosed_bubble_ghost_mask(
    cleaned: &RgbImage,
    work_box: BBox,
    group_bbox: BBox,
    surface: &SurfaceRegion,
    sibling_bboxes: &[BBox],
) -> (Vec<u8>, usize) {
    let w = work_box.width.max(0) as usize;
    let h = work_box.height.max(0) as usize;
    if !surface.is_enclosed || !surface.safe_for_flat_fill || w == 0 || h == 0 {
        return (Vec::new(), 0);
    }
    let Some(ref inner) = surface.interior_mask else {
        return (Vec::new(), 0);
    };

    let eroded3 = project_eroded_interior_mask(
        work_box,
        surface.interior_bbox,
        inner,
        3,
        sibling_bboxes,
    );
    let fill = surface.fill_rgb;
    let fill_luma = rgb_luma(fill);
    let near_box = BBox::new(
        group_bbox.x - 64,
        group_bbox.y - 64,
        group_bbox.width + 128,
        group_bbox.height + 128,
    );

    let mut raw_ghost = vec![0u8; w * h];
    let mut raw_hits = 0usize;
    for ly in 0..h {
        let gy = work_box.y + ly as i32;
        if gy < near_box.y || gy >= near_box.bottom() || gy < 0 || gy >= cleaned.height() as i32 {
            continue;
        }
        for lx in 0..w {
            let idx = ly * w + lx;
            if eroded3[idx] == 0 {
                continue;
            }
            let gx = work_box.x + lx as i32;
            if gx < near_box.x || gx >= near_box.right() || gx < 0 || gx >= cleaned.width() as i32 {
                continue;
            }
            let p = cleaned.get_pixel(gx as u32, gy as u32);
            let luma = rgb_luma([p[0], p[1], p[2]]);
            let color_dist = ((p[0] as i32 - fill[0] as i32).abs()
                + (p[1] as i32 - fill[1] as i32).abs()
                + (p[2] as i32 - fill[2] as i32).abs()) as f32;
            let is_ghost = if surface.is_dark {
                luma - fill_luma >= 32.0 || color_dist >= 82.0
            } else {
                fill_luma - luma >= 30.0 || color_dist >= 68.0
            };
            if is_ghost {
                raw_ghost[idx] = 255;
                raw_hits += 1;
            }
        }
    }
    if raw_hits < 4 {
        return (Vec::new(), 0);
    }

    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut comp = Vec::new();
    let mut filtered = vec![0u8; w * h];
    let mut ghost_pixels = 0usize;

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if visited[idx] || raw_ghost[idx] == 0 {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));
            comp.clear();
            let mut touches_wall = false;
            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);

            while let Some((cx, cy)) = queue.pop_front() {
                comp.push((cx, cy));
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let on_wall = cx == 0
                    || cy == 0
                    || cx + 1 >= w
                    || cy + 1 >= h
                    || eroded3[cy * w + (cx - 1)] == 0
                    || eroded3[cy * w + (cx + 1)] == 0
                    || eroded3[(cy - 1) * w + cx] == 0
                    || eroded3[(cy + 1) * w + cx] == 0;
                if on_wall {
                    touches_wall = true;
                }

                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < w && ny < h {
                        let nidx = ny * w + nx;
                        if !visited[nidx] && raw_ghost[nidx] > 0 {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let cw = max_x - min_x + 1;
            let ch = max_y - min_y + 1;
            if comp.len() >= 4 && !touches_wall && !is_elongated_line(cw, ch) {
                for &(px, py) in &comp {
                    filtered[py * w + px] = 255;
                }
                ghost_pixels += comp.len();
            }
        }
    }

    if ghost_pixels == 0 {
        return (Vec::new(), 0);
    }

    let mut repair_mask = dilate_square(&filtered, w, h, 2);
    let safe_clip = project_eroded_interior_mask(
        work_box,
        surface.interior_bbox,
        inner,
        1,
        sibling_bboxes,
    );
    for i in 0..(w * h) {
        if safe_clip[i] == 0 {
            repair_mask[i] = 0;
        }
    }
    (repair_mask, ghost_pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn elongated_line_rejects_bubble_arcs_but_keeps_letters() {
        assert!(is_elongated_line(120, 3));
        assert!(is_elongated_line(2, 60));
        assert!(!is_elongated_line(18, 24));
        assert!(!is_elongated_line(6, 20)); // letter 'I'
    }

    #[test]
    fn curved_bubble_arc_exiting_work_box_is_protected() {
        let mut img = RgbImage::from_pixel(200, 200, Rgb([250, 250, 250]));
        // Draw a diagonal curved bubble border from (20, 140) to (160, 40)
        for i in 0..140i32 {
            let x = (20 + i) as u32;
            let y = (140 - (i * 100) / 140) as u32;
            for dy in 0..2 {
                img.put_pixel(x, y + dy, Rgb([10, 10, 10]));
            }
        }
        // Place a small isolated glyph inside work_box at (60..72, 60..78)
        for y in 60..78 {
            for x in 60..72 {
                if x < 63 || y < 63 {
                    img.put_pixel(x, y, Rgb([15, 15, 15]));
                }
            }
        }
        let work_box = BBox::new(50, 50, 80, 80);
        let surface = SurfaceRegion {
            group_id: "b1".into(),
            kind: comic_core::SurfaceKind::Artwork,
            fill_rgb: [250, 250, 250],
            is_dark: false,
            is_enclosed: false,
            safe_for_flat_fill: false,
            eligible_for_lama: true,
            interior_bbox: work_box,
            interior_mask: None,
        };
        let (mask, count) = build_glyph_mask(&img, work_box, &[work_box], &surface, 3);
        assert!(count > 0, "glyph pixels must still be masked");
        // Verify diagonal border point inside work_box (x=90, y=90 -> lx=40, ly=40) is NOT masked
        assert_eq!(mask[40 * 80 + 40], 0, "bubble arc pixel must remain protected");
    }

    #[test]
    fn enclosed_bubble_sweep_captures_clipped_ascenders_and_ghost_qc_catches_remnants() {
        // Reproduce Strip 006 bug: white enclosed bubble (20..220, 20..200) surrounded by black border,
        // tall stylized letters spanning y=40..160 while OCR box clipped the top at y=68..160!
        let mut img = RgbImage::from_pixel(240, 240, Rgb([255, 255, 255]));
        for x in 18..222u32 {
            for dy in 0..3 {
                img.put_pixel(x, 17 + dy, Rgb([10, 10, 10]));
                img.put_pixel(x, 200 + dy, Rgb([10, 10, 10]));
            }
        }
        for y in 17..203u32 {
            for dx in 0..3 {
                img.put_pixel(17 + dx, y, Rgb([10, 10, 10]));
                img.put_pixel(220 + dx, y, Rgb([10, 10, 10]));
            }
        }
        // Tall letter stem (y=42..155) + disconnected spiky tip at y=36..50 (25px above OCR box y=68!)
        for y in 42..155u32 {
            for x in 90..102u32 {
                img.put_pixel(x, y, Rgb([12, 12, 12]));
            }
        }
        for y in 36..52u32 {
            for x in 130..142u32 {
                img.put_pixel(x, y, Rgb([12, 12, 12]));
            }
        }
        // Interior mask covers strictly (20..220, 20..200)
        let inner_bbox = BBox::new(20, 20, 200, 180);
        let inner_mask = vec![255u8; 200 * 180];
        let ocr_box = BBox::new(80, 68, 80, 92);
        let surface = SurfaceRegion {
            group_id: "shout".into(),
            kind: comic_core::SurfaceKind::FlatLightBubble,
            fill_rgb: [255, 255, 255],
            is_dark: false,
            is_enclosed: true,
            safe_for_flat_fill: true,
            eligible_for_lama: false,
            interior_bbox: inner_bbox,
            interior_mask: Some(inner_mask),
        };

        let (mask, count) = build_glyph_mask_with_neural_and_siblings(
            &img,
            inner_bbox,
            ocr_box,
            &[ocr_box],
            &surface,
            3,
            None,
            &[],
        );
        assert!(count > 0);
        // Clipped connected ascender at (95, 45) -> local (75, 25) MUST be masked
        assert_eq!(mask[25 * 200 + 75], 255, "clipped connected ascender must be swept");
        // Disconnected clipped tip at (135, 42) -> local (115, 22) MUST also be masked
        assert_eq!(mask[22 * 200 + 115], 255, "disconnected clipped spike must be swept");

        // Post-clean QC detector: simulate a half-cleaned image where only y>=68 was erased
        let mut half_cleaned = img.clone();
        for y in 68..160u32 {
            for x in 80..160u32 {
                half_cleaned.put_pixel(x, y, Rgb([255, 255, 255]));
            }
        }
        let (ghost_mask, ghost_count) =
            detect_enclosed_bubble_ghost_mask(&half_cleaned, inner_bbox, ocr_box, &surface, &[]);
        assert!(ghost_count > 100, "ghost QC must detect leftover top spikes");
        assert_eq!(ghost_mask[25 * 200 + 75], 255, "ghost QC repair mask must cover clipped stem");
        assert_eq!(ghost_mask[22 * 200 + 115], 255, "ghost QC repair mask must cover clipped tip");
    }
}
