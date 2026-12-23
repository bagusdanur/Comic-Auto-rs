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
    // Sort by (effective quality score, area) descending so whole lines win over partial fragments.
    regions.sort_by(|a, b| {
        let sa = (a.confidence as f64) * (1.0 + (a.text.len().min(40) as f64) * 0.02);
        let sb = (b.confidence as f64) * (1.0 + (b.text.len().min(40) as f64) * 0.02);
        sb.total_cmp(&sa)
            .then_with(|| b.bbox.area().cmp(&a.bbox.area()))
    });

    let mut kept: Vec<OcrRegion> = Vec::with_capacity(regions.len());
    for cand in regions {
        let dup = kept.iter().any(|existing| {
            let iou = existing.bbox.iou(&cand.bbox);
            let cont = existing.bbox.containment(&cand.bbox);
            if iou >= 0.45 {
                return true;
            }
            // If `cand` is almost fully inside `existing`, drop `cand` when `existing`
            // has >= length or similar/better confidence.
            if cont >= 0.78 && cand.bbox.area() <= existing.bbox.area() {
                return true;
            }
            false
        });
        if !dup {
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
    }
}
