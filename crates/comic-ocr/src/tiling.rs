use comic_core::OcrRegion;

/// Compute vertical tile `[top, bottom)` ranges for tall webtoon pages.
///
/// Mirrors the production fix in `translate_test.py`:
/// A tail tile shorter than half `tile_height` is folded into the previous tile so
/// text boxes sitting near the bottom edge never land in an under-sized crop where
/// DBNet fails to activate.
pub fn tile_ranges(height: u32, tile_height: u32, tile_overlap: u32) -> Vec<(u32, u32)> {
    assert!(tile_height >= 1 && tile_overlap < tile_height);
    if height == 0 {
        return Vec::new();
    }
    if height <= tile_height {
        return vec![(0, height)];
    }
    let mut ranges = Vec::new();
    let mut top = 0u32;
    while top < height {
        let bottom = (top + tile_height).min(height);
        ranges.push((top, bottom));
        if bottom == height {
            break;
        }
        top = bottom.saturating_sub(tile_overlap);
    }
    if ranges.len() > 1 {
        let last = *ranges.last().unwrap();
        if (last.1 - last.0) < (tile_height / 2).max(1) {
            ranges.pop();
            if let Some(prev) = ranges.last_mut() {
                prev.1 = height;
            }
        }
    }
    ranges
}

/// Accept a tighter re-read over a low-confidence tile detection.
/// Exact port of `retry_better()` from `translate_test.py`.
pub fn retry_better(
    joined_letters: usize,
    joined_score: f32,
    region_letters: usize,
    region_score: f32,
) -> bool {
    if joined_score <= region_score {
        return false;
    }
    joined_letters >= (region_letters / 2).max(3)
}

/// Deduplicate OCR regions produced across overlapping tiles.
/// Prefers higher-confidence and fuller line detections over fragmented sub-word duplicates
/// (fixes historical orphan-word containment issue from commit `adc42d9`).
pub fn deduplicate_regions(mut regions: Vec<OcrRegion>) -> Vec<OcrRegion> {
    // Sort by (effective quality score using alphanumeric char count, area) descending
    // so full-height lines win over clipped tile-seam duplicates that merely carry an extra `.`!
    regions.sort_by(|a, b| {
        let alnum_a = a.text.chars().filter(|c| c.is_alphanumeric()).count().min(40);
        let alnum_b = b.text.chars().filter(|c| c.is_alphanumeric()).count().min(40);
        let sa = (a.confidence as f64) * (1.0 + (alnum_a as f64) * 0.02);
        let sb = (b.confidence as f64) * (1.0 + (alnum_b as f64) * 0.02);
        sb.total_cmp(&sa)
            .then_with(|| b.bbox.area().cmp(&a.bbox.area()))
    });

    let mut kept: Vec<OcrRegion> = Vec::with_capacity(regions.len());
    for cand in regions {
        let cand_norm = comic_core::normalize_alnum_lower(&cand.text);
        let mut merged_into: Option<usize> = None;
        for (idx, existing) in kept.iter().enumerate() {
            let iou = existing.bbox.iou(&cand.bbox);
            let cont = existing.bbox.containment(&cand.bbox);
            if iou >= 0.45 {
                merged_into = Some(idx);
                break;
            }
            // If `cand` is almost fully inside `existing`, drop `cand` when `existing`
            // has >= length or similar/better confidence.
            if cont >= 0.78 && cand.bbox.area() <= existing.bbox.area() {
                merged_into = Some(idx);
                break;
            }
            // Text-aware tile-seam duplicate suppression: when a tile boundary clips the
            // bottom/top of a line (e.g. `THAT WAS LOVE` y=1384..1420 vs `THAT WAS LOVE.`
            // y=1402..1425 with iou=0.43, cont=0.76), identical/substring text with clear
            // spatial overlap is always a duplicate seam detection.
            if cand_norm.len() >= 4 && (iou >= 0.25 || cont >= 0.55) {
                let exist_norm = comic_core::normalize_alnum_lower(&existing.text);
                if !exist_norm.is_empty()
                    && (exist_norm == cand_norm
                        || exist_norm.contains(&cand_norm)
                        || cand_norm.contains(&exist_norm))
                {
                    merged_into = Some(idx);
                    break;
                }
            }
        }
        if let Some(idx) = merged_into {
            // If both represent the same line at a tile seam, union their bboxes so no top/bottom
            // pixels escape cleaning when the seam box extends 3-6px past the winning box.
            let existing = &mut kept[idx];
            let exist_norm = comic_core::normalize_alnum_lower(&existing.text);
            if !cand_norm.is_empty() && cand_norm == exist_norm {
                let u = existing.bbox.union(&cand.bbox);
                let max_h = existing.bbox.height.max(cand.bbox.height);
                if u.height * 10 <= max_h * 14 {
                    existing.bbox = u;
                    if cand.text.len() > existing.text.len() {
                        existing.text = cand.text;
                    }
                }
            }
        } else {
            kept.push(cand);
        }
    }
    // Sort deterministically by reading order (row bucket 12px, then x)
    kept.sort_by_key(|r| (r.bbox.y / 12, r.bbox.x));
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use comic_core::BBox;

    #[test]
    fn tail_folding_prevents_short_last_tile() {
        let ranges = tile_ranges(13000, 1600, 200);
        assert!(ranges.last().unwrap().1 == 13000);
        let last = ranges.last().unwrap();
        assert!(last.1 - last.0 >= 800, "tail tile should be folded: {:?}", ranges);
    }

    #[test]
    fn retry_better_matches_production_case() {
        // "TXENSNIAOE" (10, 0.25) replaced by "WEEK, RIGHT?" (9 letters, 0.97)
        assert!(retry_better(9, 0.97, 10, 0.25));
        assert!(!retry_better(2, 0.99, 10, 0.25));
        assert!(!retry_better(10, 0.50, 10, 0.80));
    }

    #[test]
    fn dedup_removes_contained_subword_fragment() {
        let full = OcrRegion {
            id: "r1".into(),
            text: "MOVING NEXT WEEK".into(),
            confidence: 0.96,
            bbox: BBox::new(100, 200, 220, 32),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let sub = OcrRegion {
            id: "r2".into(),
            text: "NEXT".into(),
            confidence: 0.92,
            bbox: BBox::new(165, 202, 60, 28),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let res = deduplicate_regions(vec![sub, full]);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].text, "MOVING NEXT WEEK");

        // Case 8 (My Experience Ch.3 p008): clipped seam duplicate `THAT WAS LOVE.` (iou=0.43, cont=0.76)
        let full_love = OcrRegion {
            id: "r10".into(),
            text: "THAT WAS LOVE".into(),
            confidence: 0.99,
            bbox: BBox::new(261, 1384, 277, 36),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let seam_love = OcrRegion {
            id: "r11".into(),
            text: "THAT WAS LOVE.".into(),
            confidence: 0.98,
            bbox: BBox::new(258, 1402, 284, 23),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let res2 = deduplicate_regions(vec![seam_love, full_love]);
        assert_eq!(res2.len(), 1, "clipped seam duplicate must be dropped: {:?}", res2);
        assert_eq!(res2[0].bbox.y, 1384, "full unclipped top y must be preserved");
        assert_eq!(res2[0].bbox.bottom(), 1425, "union must cover bottom of seam box");
        assert_eq!(res2[0].text, "THAT WAS LOVE.");
    }
}
