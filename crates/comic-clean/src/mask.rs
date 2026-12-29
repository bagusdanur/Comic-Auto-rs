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
    let w = work_box.width.max(0) as usize;
    let h = work_box.height.max(0) as usize;
    if w == 0 || h == 0 {
        return (Vec::new(), 0);
    }
    let fill = surface.fill_rgb;
    let fill_luma = rgb_luma(fill);

    // 1. Mark candidate ink pixels only inside the OCR line sub-boxes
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
        let sub_pad = if surface.safe_for_flat_fill { 4 } else { 3 };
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
            // Compute average luminance of this component so bright white-outlined display headlines
            // on artwork (e.g. `"THE WILD HORSE OF DISTRICT 0"`, 604x47px) are NEVER mistaken for
            // dark curved bubble outlines!
            let avg_comp_luma = if !comp.is_empty() {
                let mut sum = 0.0f32;
                let step = (comp.len() / 64).max(1);
                let mut n_samp = 0usize;
                for &(px, py) in comp.iter().step_by(step) {
                    let gx = (work_box.x as usize + px) as u32;
                    let gy = (work_box.y as usize + py) as u32;
                    if gx < img.width() && gy < img.height() {
                        let p = img.get_pixel(gx, gy);
                        sum += rgb_luma([p[0], p[1], p[2]]);
                        n_samp += 1;
                    }
                }
                if n_samp > 0 { sum / n_samp as f32 } else { 0.0 }
            } else {
                0.0
            };
            let is_thin_or_hollow = density < 0.34 || ch <= 10 || cw <= 10;
            let is_dark_border_candidate =
                (surface.safe_for_flat_fill || (!neural_only_artwork && avg_comp_luma < 105.0))
                    && !( !surface.safe_for_flat_fill && ch >= 24 && cw >= 120 );
            let is_curved_border = is_dark_border_candidate
                && touches_edge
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

    let mut count = dilated.iter().filter(|&&v| v > 0).count();
    // Safety fallback for outlined display headlines on Artwork (`eligible_for_lama`):
    // if connected-component filtering yielded an empty mask on a verified OCR box over artwork,
    // mask the padded OCR sub-boxes directly so MI-GAN/LaMa cleanly removes the display text
    // instead of abandoning it as `EMPTY_GLYPH_MASK`!
    if count == 0 && surface.eligible_for_lama && !surface.is_enclosed && !region_bboxes.is_empty() {
        for sub in region_bboxes {
            let sx1 = (sub.x - 2 - work_box.x).clamp(0, work_box.width) as usize;
            let sy1 = (sub.y - 2 - work_box.y).clamp(0, work_box.height) as usize;
            let sx2 = (sub.right() + 2 - work_box.x).clamp(0, work_box.width) as usize;
            let sy2 = (sub.bottom() + 2 - work_box.y).clamp(0, work_box.height) as usize;
            for ly in sy1..sy2 {
                for lx in sx1..sx2 {
                    dilated[ly * w + lx] = 255;
                }
            }
        }
        count = dilated.iter().filter(|&&v| v > 0).count();
    }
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
}
