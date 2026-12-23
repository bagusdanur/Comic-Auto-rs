use anyhow::Result;
use comic_core::BBox;
use image::{
    GrayImage, RgbImage,
    imageops::{self, FilterType},
};
use ort::session::Session;
use ort::value::Tensor;
use std::collections::VecDeque;

pub const CTD_INPUT_SIZE: u32 = 1024;

#[derive(Debug, Clone)]
pub struct CtdConfig {
    pub conf_thresh: f32,
    pub nms_thresh: f32,
    pub det_thresh: f32,
    pub det_box_thresh: f32,
    pub det_unclip_ratio: f32,
}

impl Default for CtdConfig {
    fn default() -> Self {
        Self {
            conf_thresh: 0.38,
            nms_thresh: 0.35,
            det_thresh: 0.30,
            det_box_thresh: 0.48,
            det_unclip_ratio: 1.55,
        }
    }
}

/// Output of a single Comic Text Detector (`dmMaze/comic-text-detector`) pass on one tile.
pub struct CtdTileOutput {
    /// Text-line bounding boxes (`det` DBNet head) in tile pixel coordinates.
    pub line_boxes: Vec<BBox>,
    /// Dialogue/bubble text-block bounding boxes (`blk` YOLOv5 head) in tile pixel coordinates.
    pub block_boxes: Vec<BBox>,
    /// Neural pixel-level text segmentation probability map (`0..255`) in tile pixel coordinates.
    pub text_mask: GrayImage,
}

/// Run Comic Text Detector ONNX (`[1, 3, 1024, 1024]` -> `blk`, `seg`, `det`) on a single tile.
pub fn detect_tile_ctd(
    session: &mut Session,
    tile: &RgbImage,
    cfg: &CtdConfig,
) -> Result<CtdTileOutput> {
    let (src_w, src_h) = tile.dimensions();
    if src_w == 0 || src_h == 0 {
        return Ok(CtdTileOutput {
            line_boxes: Vec::new(),
            block_boxes: Vec::new(),
            text_mask: GrayImage::new(src_w, src_h),
        });
    }

    let side = CTD_INPUT_SIZE;
    let r = (side as f32 / src_w as f32).min(side as f32 / src_h as f32);
    let unpad_w = ((src_w as f32 * r).round() as u32).clamp(1, side);
    let unpad_h = ((src_h as f32 * r).round() as u32).clamp(1, side);

    let resized = if unpad_w == src_w && unpad_h == src_h {
        tile.clone()
    } else {
        imageops::resize(tile, unpad_w, unpad_h, FilterType::Triangle)
    };

    // Letterbox into [1, 3, 1024, 1024] with bottom/right zero padding (exact dmMaze `letterbox` spec),
    // RGB channel order normalized to 0..1.
    let plane = (side as usize) * (side as usize);
    let mut input_data = vec![0.0f32; 3 * plane];
    let raw = resized.as_raw();
    let rw = unpad_w as usize;
    let rh = unpad_h as usize;
    let stride = side as usize;

    for y in 0..rh {
        let dst_row = y * stride;
        let src_row = y * rw;
        for x in 0..rw {
            let sp = (src_row + x) * 3;
            let di = dst_row + x;
            input_data[di] = raw[sp] as f32 / 255.0;
            input_data[plane + di] = raw[sp + 1] as f32 / 255.0;
            input_data[2 * plane + di] = raw[sp + 2] as f32 / 255.0;
        }
    }

    let tensor = Tensor::from_array(([1usize, 3, stride, stride], input_data))?;
    let input_name = session
        .inputs()
        .first()
        .map(|i| i.name().to_string())
        .unwrap_or_else(|| "images".to_string());

    let outputs = session.run(vec![(input_name, tensor)])?;

    let mut blk_tensor: Option<(Vec<usize>, Vec<f32>)> = None;
    let mut seg_tensor: Option<(Vec<usize>, Vec<f32>)> = None;
    let mut det_tensor: Option<(Vec<usize>, Vec<f32>)> = None;

    for (name, val) in outputs.iter() {
        let (shape, data) = val.try_extract_tensor::<f32>()?;
        let dims: Vec<usize> = shape.iter().map(|&d| d.max(0) as usize).collect();
        if name == "blk" || name == "bbox_preds" || dims.len() == 3 {
            blk_tensor = Some((dims, data.to_vec()));
        } else if name == "seg" || name == "mask" || (dims.len() == 4 && dims[1] == 1) {
            seg_tensor = Some((dims, data.to_vec()));
        } else if name == "det" || (dims.len() == 4 && dims[1] == 2) {
            det_tensor = Some((dims, data.to_vec()));
        }
    }

    let scale_x = src_w as f32 / unpad_w as f32;
    let scale_y = src_h as f32 / unpad_h as f32;

    // 1. Parse YOLOv5 text blocks (`blk` / `bbox_preds`: [1, N, 7])
    let block_boxes = if let Some((dims, data)) = blk_tensor {
        parse_ctd_blocks(
            &dims,
            &data,
            scale_x,
            scale_y,
            src_w,
            src_h,
            cfg.conf_thresh,
            cfg.nms_thresh,
        )
    } else {
        Vec::new()
    };

    // 2. Parse DBNet text lines (`det`: [1, 2, 1024, 1024], channel 0 = prob map) when present.
    // Quantized `ctd-int8.onnx` exports only `bbox_preds` + `mask` and is paired with PP-OCR DBNet lines.
    let mut line_boxes = if let Some((dims, data)) = det_tensor {
        parse_ctd_lines(
            &dims,
            &data,
            unpad_w as usize,
            unpad_h as usize,
            scale_x,
            scale_y,
            src_w,
            src_h,
            cfg.det_thresh,
            cfg.det_box_thresh,
            cfg.det_unclip_ratio,
        )
    } else {
        Vec::new()
    };

    // Fallback: if a compact high-confidence text block has zero DBNet lines inside it
    // (only when `det` head was present in standalone CTD mode).
    if !line_boxes.is_empty() {
        for blk in &block_boxes {
            if blk.width < 8 || blk.height < 8 || blk.height > 120 {
                continue;
            }
            let covered = line_boxes
                .iter()
                .any(|l| blk.containment(l) >= 0.30 || blk.iou(l) >= 0.18);
            if !covered {
                line_boxes.push(*blk);
            }
        }
    }

    // 3. Parse neural text segmentation mask (`seg` / `mask`: [1, 1, 1024, 1024])
    let text_mask = if let Some((dims, data)) = seg_tensor {
        parse_ctd_mask(&dims, &data, unpad_w, unpad_h, src_w, src_h)
    } else {
        GrayImage::new(src_w, src_h)
    };

    Ok(CtdTileOutput {
        line_boxes,
        block_boxes,
        text_mask,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_ctd_blocks(
    dims: &[usize],
    data: &[f32],
    scale_x: f32,
    scale_y: f32,
    src_w: u32,
    src_h: u32,
    conf_thresh: f32,
    nms_thresh: f32,
) -> Vec<BBox> {
    if dims.len() != 3 || dims[2] < 6 {
        return Vec::new();
    }
    let count = dims[1];
    let cols = dims[2];
    let mut cands: Vec<(f32, BBox)> = Vec::new();

    for i in 0..count {
        let base = i * cols;
        if base + cols > data.len() {
            break;
        }
        let obj = data[base + 4];
        if obj < conf_thresh {
            continue;
        }
        let mut best_cls = 0.0f32;
        for c in 5..cols {
            if data[base + c] > best_cls {
                best_cls = data[base + c];
            }
        }
        let score = obj * best_cls;
        if score < conf_thresh {
            continue;
        }
        let cx = data[base];
        let cy = data[base + 1];
        let bw = data[base + 2];
        let bh = data[base + 3];
        if bw <= 1.0 || bh <= 1.0 {
            continue;
        }
        let x1 = ((cx - bw * 0.5) * scale_x).floor() as i32;
        let y1 = ((cy - bh * 0.5) * scale_y).floor() as i32;
        let x2 = ((cx + bw * 0.5) * scale_x).ceil() as i32;
        let y2 = ((cy + bh * 0.5) * scale_y).ceil() as i32;
        let bbox = BBox::new(x1, y1, x2 - x1, y2 - y1).clamp(src_w, src_h);
        if bbox.width >= 6 && bbox.height >= 6 {
            cands.push((score, bbox));
        }
    }

    // Greedy NMS descending by score
    cands.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut kept: Vec<BBox> = Vec::new();
    for (_, cand) in cands {
        if kept.iter().any(|k| k.iou(&cand) as f32 >= nms_thresh) {
            continue;
        }
        kept.push(cand);
    }
    kept
}

#[allow(clippy::too_many_arguments)]
fn parse_ctd_lines(
    dims: &[usize],
    data: &[f32],
    unpad_w: usize,
    unpad_h: usize,
    scale_x: f32,
    scale_y: f32,
    src_w: u32,
    src_h: u32,
    thresh: f32,
    box_thresh: f32,
    unclip_ratio: f32,
) -> Vec<BBox> {
    if dims.len() != 4 {
        return Vec::new();
    }
    let out_h = dims[2];
    let out_w = dims[3];
    if data.len() < out_h * out_w {
        return Vec::new();
    }
    let valid_w = unpad_w.min(out_w);
    let valid_h = unpad_h.min(out_h);
    let probs = &data[0..out_h * out_w];

    let mut visited = vec![false; valid_w * valid_h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();

    for y in 0..valid_h {
        for x in 0..valid_w {
            let vidx = y * valid_w + x;
            if visited[vidx] || probs[y * out_w + x] <= thresh {
                continue;
            }
            visited[vidx] = true;
            queue.push_back((x, y));

            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);
            let mut sum_prob = 0.0f32;
            let mut count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                sum_prob += probs[cy * out_w + cx];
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
                    if nx < valid_w && ny < valid_h {
                        let nv = ny * valid_w + nx;
                        if !visited[nv] && probs[ny * out_w + nx] > thresh {
                            visited[nv] = true;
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

    boxes
}

fn parse_ctd_mask(
    dims: &[usize],
    data: &[f32],
    unpad_w: u32,
    unpad_h: u32,
    src_w: u32,
    src_h: u32,
) -> GrayImage {
    if dims.len() != 4 {
        return GrayImage::new(src_w, src_h);
    }
    let out_h = dims[2];
    let out_w = dims[3];
    if data.len() < out_h * out_w {
        return GrayImage::new(src_w, src_h);
    }
    let uw = (unpad_w as usize).min(out_w);
    let uh = (unpad_h as usize).min(out_h);
    let mut cropped = GrayImage::new(uw as u32, uh as u32);
    for y in 0..uh {
        let row = y * out_w;
        for x in 0..uw {
            let v = (data[row + x] * 255.0).round().clamp(0.0, 255.0) as u8;
            cropped.put_pixel(x as u32, y as u32, image::Luma([v]));
        }
    }
    if uw as u32 == src_w && uh as u32 == src_h {
        cropped
    } else {
        imageops::resize(&cropped, src_w, src_h, FilterType::Triangle)
    }
}

/// Merge overlapping CTD text blocks across vertical webtoon tile seams.
pub fn deduplicate_blocks(mut blocks: Vec<BBox>) -> Vec<BBox> {
    blocks.sort_by(|a, b| b.area().cmp(&a.area()));
    let mut merged: Vec<BBox> = Vec::new();
    for cand in blocks {
        let mut absorbed = false;
        for existing in &mut merged {
            if existing.iou(&cand) >= 0.42 || existing.containment(&cand) >= 0.72 {
                *existing = existing.union(&cand);
                absorbed = true;
                break;
            }
        }
        if !absorbed {
            merged.push(cand);
        }
    }
    merged.sort_by_key(|b| (b.y / 24, b.x));
    merged
}

/// Assign each OCR line box to its best enclosing CTD dialogue block (`containment >= 0.50`).
pub fn assign_block_id(line_box: &BBox, blocks: &[BBox]) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (idx, blk) in blocks.iter().enumerate() {
        let inter = line_box.intersection_area(blk);
        if inter <= 0 {
            continue;
        }
        let line_cov = inter as f64 / (line_box.area().max(1) as f64);
        if line_cov >= 0.50 {
            if best.is_none_or(|(_, sc)| line_cov > sc) {
                best = Some((idx, line_cov));
            }
        }
    }
    best.map(|(idx, _)| idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_blocks_merges_tile_seam_duplicates() {
        let a = BBox::new(100, 1480, 240, 110);
        let b = BBox::new(102, 1485, 236, 115);
        let c = BBox::new(450, 1500, 180, 90);
        let out = deduplicate_blocks(vec![a, b, c]);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn assign_block_id_picks_enclosing_block() {
        let blocks = vec![BBox::new(50, 50, 200, 150), BBox::new(300, 50, 200, 150)];
        let line1 = BBox::new(70, 80, 140, 24);
        let line2 = BBox::new(320, 90, 150, 24);
        let stray = BBox::new(600, 400, 80, 24);
        assert_eq!(assign_block_id(&line1, &blocks), Some(0));
        assert_eq!(assign_block_id(&line2, &blocks), Some(1));
        assert_eq!(assign_block_id(&stray, &blocks), None);
    }
}
