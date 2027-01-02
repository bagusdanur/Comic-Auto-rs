use comic_core::{BBox, DialogueGroup, OcrRegion};
use image::RgbImage;
use regex::Regex;
use std::sync::OnceLock;

/// Row bucket height in pixels matching production `ROW_BUCKET = 12` in `translate_text_test.py`.
const ROW_BUCKET: i32 = 12;

#[derive(Debug, Clone)]
pub struct GroupingConfig {
    pub min_confidence: f32,
    pub min_y: i32,
    pub max_rotated_angle_deg: f32,
    /// Sort bubbles right-to-left within horizontal bands (Japanese Manga).
    pub rtl_reading_order: bool,
    /// Enable vertical column merging and right-to-left column ordering inside bubbles (Japanese / vertical Chinese).
    pub vertical_text_mode: bool,
}

impl Default for GroupingConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.55,
            min_y: 0,
            max_rotated_angle_deg: 22.0,
            rtl_reading_order: false,
            vertical_text_mode: false,
        }
    }
}

fn promo_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:luacomic\.(?:org|net|com)|luna\s*toons?|lunatoons|nyx\s*scans?|nyxscans|diva\s*scans?(?:\.?org|\.?com)?|diva\s*toons?(?:\.?com|\.?org)?|ivatoon\.com|mgeko|mangageko|manhuaus|kunmanga|rin[krd][oc0]\s*c?o?[nm][hi1l]?[ce]?s?|rinkocomics|rinko\s*comics?|conhics\.com|comcs\.com|ken\s*comics?|ken\s*scans?|luster\s*scans?|asura\s*scans?|thunder\s*scans?|en-thunderscans|vortex\s*scans?|mist\s*scans?|ecomix\.com|staff\s+worked\s+on\s+this\s+chapter|worked\s+on\s+this\s+chapter|read\s+(?:only\s+)?at|read\s+this\s+ser[il]es|read\s+the\s+chapter\s+on|support\s+us|your\s+support\s+means|reader\s+that\s+does\s+not\s+support|website\s*has\s*been\s*detected|continuing\s+to\s+publish|quality\s+and\s+translation|through\s+scanning|following\s+[qo]r\s+code|our\s+current\s+link|discor[do]\.gg/|dsc\.gg/|patreon\.com|\.org\b|\.com\b|\.net\b|^\s*(?:a?\s*warning!?|reach\s+out!?|find\s+us!?|scan\s+me!?|rinko|rinkc|inko|rink|cs\.com|ics\.com)\s*$)",
        )
        .unwrap()
    })
}

fn garbage_sfx_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[^A-Za-z0-9\p{Hangul}\p{Han}\p{Hiragana}\p{Katakana}]+$").unwrap())
}

fn clean_ocr_fragment(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn substantive_char_count(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

fn is_cjk_no_space_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x30FF // CJK punctuation, Hiragana, Katakana
            | 0x3400..=0x4DBF // CJK Unified Ext A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs (Hanzi / Kanji)
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF60 // Fullwidth punctuation
    )
}

fn is_vertical_box(b: &BBox) -> bool {
    b.height as f64 >= b.width as f64 * 1.35 && b.height >= 24
}

/// Reading-order sort using 12px row buckets so words on the same slightly tilted line
/// sort left-to-right instead of scrambling by raw `y`.
fn reading_order_key(bbox: &BBox) -> (i32, i32) {
    let bucket = (bbox.center_y() as i32) / ROW_BUCKET;
    (bucket, bbox.x)
}

/// Group raw OCR lines into logical speech-bubble / caption dialogue groups.
/// Preserves production rules:
/// - filters below `min_y`, pure punctuation noise, and ultra-low-confidence garbage
/// - separates strongly rotated glyphs from horizontal bubble lines
/// - merges vertically stacked lines belonging to the same bubble (and vertical columns in JP/ZH mode)
/// - orders fragments inside each group with `ROW_BUCKET = 12` (or RTL column order in JP mode)
pub fn group_ocr_regions(regions: &[OcrRegion], cfg: &GroupingConfig) -> Vec<DialogueGroup> {
    group_ocr_regions_inner(regions, None, cfg)
}

/// Image-aware variant of `group_ocr_regions`: prevents merging two OCR lines across
/// a dark panel/bubble border or across a white-bubble -> colored-panel transition,
/// and suppresses edge-clamped partial watermark fragments (e.g. `"COMIC"`) on credited pages.
pub fn group_ocr_regions_with_image(
    regions: &[OcrRegion],
    img: &RgbImage,
    cfg: &GroupingConfig,
) -> Vec<DialogueGroup> {
    group_ocr_regions_inner(regions, Some(img), cfg)
}

fn is_hangul_or_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0xAC00..=0xD7A3 // Hangul Syllables
            | 0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Unified Ext A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
    )
}

/// Returns `true` when the narrow ring around `bbox` sits on a clean uniform speech-bubble
/// interior (pure/off-white or solid dark fill with low luminance variance) rather than busy artwork.
fn is_on_uniform_bubble_bg(img: &RgbImage, bbox: BBox) -> bool {
    let (w, h) = img.dimensions();
    if w < 8 || h < 8 {
        return false;
    }
    let ring = bbox.expand(6, 6, w, h);
    let mut lumas = Vec::new();
    let mut white_like = 0usize;
    let mut dark_like = 0usize;
    let mut sample = |x: u32, y: u32| {
        if x < w && y < h {
            let p = img.get_pixel(x, y);
            let min_c = p[0].min(p[1]).min(p[2]);
            let max_c = p[0].max(p[1]).max(p[2]);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            lumas.push(luma);
            if min_c >= 215 && (max_c - min_c) <= 32 {
                white_like += 1;
            } else if max_c <= 48 && (max_c - min_c) <= 24 {
                dark_like += 1;
            }
        }
    };
    let x1 = ring.x.max(0) as u32;
    let x2 = (ring.right() - 1).max(0) as u32;
    let y1 = ring.y.max(0) as u32;
    let y2 = (ring.bottom() - 1).max(0) as u32;
    for x in (x1..=x2.min(w - 1)).step_by(2) {
        sample(x, y1.min(h - 1));
        sample(x, y2.min(h - 1));
    }
    for y in (y1..=y2.min(h - 1)).step_by(2) {
        sample(x1.min(w - 1), y);
        sample(x2.min(w - 1), y);
    }
    if lumas.len() < 8 {
        return false;
    }
    let total = lumas.len() as f32;
    let mean = lumas.iter().sum::<f32>() / total;
    let var = lumas
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f32>()
        / total;
    let std = var.sqrt();
    let uniform_frac = (white_like.max(dark_like) as f32) / total;
    uniform_frac >= 0.72 && std <= 30.0
}

/// Find robust vertical ink span `[y1..y2]` inside `[x1..x2, bbox.y..bbox.bottom()]`
/// using per-column 25th/75th-percentile ink bounds (immune to stray hair/artwork poking
/// into one corner of the box, e.g. character hair directly below `TO` in `TONIGHT?`).
fn tight_ink_y_span(img: &RgbImage, bbox: BBox, x1: i32, x2: i32, bg_luma: f32) -> (i32, i32) {
    let (w, h) = img.dimensions();
    let ux1 = x1.clamp(0, w as i32 - 1) as u32;
    let ux2 = x2.clamp(ux1 as i32 + 1, w as i32) as u32;
    let uy1 = (bbox.y - 4).clamp(0, h as i32 - 1) as u32;
    let uy2 = (bbox.bottom() + 4).clamp(uy1 as i32 + 1, h as i32) as u32;
    let dark_bg = bg_luma < 115.0;
    let mut col_tops: Vec<u32> = Vec::new();
    let mut col_bots: Vec<u32> = Vec::new();
    for x in ux1..ux2 {
        let mut mn = u32::MAX;
        let mut mx = 0u32;
        for y in uy1..uy2 {
            let p = img.get_pixel(x, y);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            let is_ink = if dark_bg {
                luma > bg_luma + 55.0
            } else {
                luma < bg_luma - 55.0
            };
            if is_ink {
                mn = mn.min(y);
                mx = mx.max(y);
            }
        }
        if mn <= mx && mx - mn >= 6 {
            col_tops.push(mn);
            col_bots.push(mx);
        }
    }
    if col_tops.len() >= 6 {
        col_tops.sort_unstable();
        col_bots.sort_unstable();
        let top = col_tops[col_tops.len() / 3];
        let bot = col_bots[(col_bots.len() * 2) / 3];
        if bot > top + 8 {
            return (top as i32, (bot + 1) as i32);
        }
    }
    (bbox.y, bbox.bottom())
}

/// Refine a horizontal split column inside `[win_x1..win_x2]` using pixel ink projections,
/// strongly preferring empty ink columns where vertical text height/baseline shifts across the boundary.
fn refine_horizontal_split_x(
    img: &RgbImage,
    bbox: BBox,
    est_x: i32,
    win_x1: i32,
    win_x2: i32,
) -> i32 {
    let (w, h) = img.dimensions();
    let bg_luma = sample_box_bg_stats(img, bbox).0;
    let dark_bg = bg_luma < 115.0;
    let sx1 = win_x1.clamp(bbox.x + 12, (bbox.right() - 12).max(bbox.x + 12));
    let sx2 = win_x2.clamp(sx1, (bbox.right() - 12).max(sx1));
    if sx2 <= sx1 + 2 {
        return est_x.clamp(bbox.x + 12, (bbox.right() - 12).max(bbox.x + 12));
    }
    let uy1 = (bbox.y - 4).clamp(0, h as i32 - 1) as u32;
    let uy2 = (bbox.bottom() + 4).clamp(uy1 as i32 + 1, h as i32) as u32;

    let col_ink_span = |x: i32| -> Option<(u32, u32)> {
        if x < 0 || x >= w as i32 {
            return None;
        }
        let mut mn = u32::MAX;
        let mut mx = 0u32;
        for y in uy1..uy2 {
            let p = img.get_pixel(x as u32, y);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            let is_ink = if dark_bg {
                luma > bg_luma + 55.0
            } else {
                luma < bg_luma - 55.0
            };
            if is_ink {
                mn = mn.min(y);
                mx = mx.max(y);
            }
        }
        if mn <= mx { Some((mn, mx)) } else { None }
    };

    let mut best_x = est_x.clamp(sx1, sx2);
    let mut best_score = f32::NEG_INFINITY;
    let mut x = sx1;
    while x <= sx2 {
        if col_ink_span(x).is_none() {
            let start = x;
            while x <= sx2 && col_ink_span(x).is_none() {
                x += 1;
            }
            let end = x - 1;
            let gap_w = (end - start + 1) as f32;
            let mid = (start + end) / 2;
            // Measure vertical baseline/height step between 28px left vs 28px right of gap
            let mut l_bot = 0u32;
            let mut l_top = u32::MAX;
            for lx in (start - 28).max(bbox.x)..start {
                if let Some((mn, mx)) = col_ink_span(lx) {
                    l_top = l_top.min(mn);
                    l_bot = l_bot.max(mx);
                }
            }
            let mut r_bot = 0u32;
            let mut r_top = u32::MAX;
            for rx in (end + 1)..=(end + 28).min(bbox.right() - 1) {
                if let Some((mn, mx)) = col_ink_span(rx) {
                    r_top = r_top.min(mn);
                    r_bot = r_bot.max(mx);
                }
            }
            let step_bonus = if l_top <= l_bot && r_top <= r_bot {
                let bot_diff = (l_bot as i32 - r_bot as i32).abs() as f32;
                let h_diff = ((l_bot - l_top) as i32 - (r_bot - r_top) as i32).abs() as f32;
                (bot_diff + h_diff * 0.6) * 2.5
            } else {
                0.0
            };
            let dist_pen = (mid - est_x).abs() as f32 * 0.45;
            let score = gap_w * 3.0 + step_bonus - dist_pen;
            if score > best_score {
                best_score = score;
                best_x = mid;
            }
        } else {
            x += 1;
        }
    }
    best_x
}

/// Split an ASCII line at a token/glued-word boundary closest to `target_char_idx`.
fn split_ascii_text_near(text: &str, target_char_idx: usize) -> Option<(String, String)> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len < 8 || !text.is_ascii() {
        return None;
    }
    // 1. Prefer an existing space within +-2 bytes of target_char_idx
    let mut best_space: Option<usize> = None;
    let mut best_dist = usize::MAX;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b' ' && idx >= 3 && idx + 3 < len {
            let d = idx.abs_diff(target_char_idx);
            if d <= 2 && d < best_dist {
                best_dist = d;
                best_space = Some(idx);
            }
        }
    }
    if let Some(sp) = best_space {
        let l = text[..sp].trim();
        let r = text[sp + 1..].trim();
        if substantive_char_count(l) >= 3 && substantive_char_count(r) >= 3 {
            return Some((l.to_string(), r.to_string()));
        }
    }
    // 2. Handle two words colliding with zero space (e.g. `"T'S TOO LATESHOULD I EAT"` -> `"T'S TOO LATE"` + `"SHOULD I EAT"`)
    let mut tok_start = target_char_idx.min(len - 1);
    while tok_start > 0 && bytes[tok_start - 1] != b' ' {
        tok_start -= 1;
    }
    let mut tok_end = target_char_idx.min(len);
    while tok_end < len && bytes[tok_end] != b' ' {
        tok_end += 1;
    }
    let token = &text[tok_start..tok_end];
    if token.len() >= 8 {
        let upper = token.to_ascii_uppercase();
        const BOUNDARY_WORDS: &[&str] = &[
            "SHOULD", "COULD", "WOULD", "WHAT", "WHEN", "WHERE", "WHY", "HOW", "THAT", "THIS",
            "THERE", "THEN", "THEY", "THEM", "HAVE", "BEEN", "WILL", "JUST", "HERE", "NEVER",
            "ALWAYS", "CAN'T", "DON'T", "WON'T", "IT'S", "I'M", "YOU'RE", "WE'RE",
        ];
        let mut best_split: Option<usize> = None;
        let mut best_d = usize::MAX;
        for word in BOUNDARY_WORDS {
            if let Some(pos) = upper.find(word) {
                // Split right BEFORE `word` (e.g. LATE|SHOULD)
                if pos >= 3 && pos + word.len() == upper.len() {
                    let abs_idx = tok_start + pos;
                    let d = abs_idx.abs_diff(target_char_idx);
                    if d <= 4 && d < best_d {
                        best_d = d;
                        best_split = Some(abs_idx);
                    }
                }
            }
        }
        if let Some(sp) = best_split {
            let l = text[..sp].trim();
            let r = text[sp..].trim();
            if substantive_char_count(l) >= 3 && substantive_char_count(r) >= 3 {
                return Some((l.to_string(), r.to_string()));
            }
        }
    }
    None
}

/// Pre-pass before clustering: split horizontally fused OCR regions where two distinct nearby
/// phrases were merged into one wide OCR detection box (e.g. `"TONIGHT?I'M SCREWED."` or
/// `"T'S TOO LATESHOULD I EAT"` colliding with a stacked phrase column).
/// Returns `(working_regions, split_origin_ids)` so halves from the same split never re-merge.
fn split_horizontally_fused_regions(
    regions: &[&OcrRegion],
    img: Option<&RgbImage>,
) -> (Vec<OcrRegion>, Vec<Option<usize>>) {
    let mut out_regions: Vec<OcrRegion> = Vec::with_capacity(regions.len() + 4);
    let mut out_origins: Vec<Option<usize>> = Vec::with_capacity(regions.len() + 4);
    let mut next_split_id = 1usize;

    for (idx, r) in regions.iter().enumerate() {
        let cleaned = clean_ocr_fragment(&r.text);
        if promo_regex().is_match(&cleaned) || !cleaned.is_ascii() {
            out_regions.push((*r).clone());
            out_origins.push(None);
            continue;
        }

        // Rule A: Terminal punctuation (`?` or `!`) immediately followed by a letter with NO space
        // (e.g. `"TONIGHT?I'M SCREWED."` -> `"TONIGHT?"` + `"I'M SCREWED."`).
        let mut punct_split: Option<usize> = None;
        let bytes = cleaned.as_bytes();
        for p in 2..bytes.len().saturating_sub(2) {
            if (bytes[p] == b'?' || bytes[p] == b'!') && bytes[p + 1].is_ascii_alphabetic() {
                let left_alnum = substantive_char_count(&cleaned[..=p]);
                let right_alnum = substantive_char_count(&cleaned[p + 1..]);
                if left_alnum >= 2 && right_alnum >= 2 {
                    punct_split = Some(p);
                    break;
                }
            }
        }
        if let Some(p) = punct_split {
            let left_txt = cleaned[..=p].trim().to_string();
            let right_txt = cleaned[p + 1..].trim().to_string();
            let frac = (p + 1) as f64 / cleaned.len().max(1) as f64;
            let est_x = r.bbox.x + (r.bbox.width as f64 * frac).round() as i32;
            let margin = ((r.bbox.width as f64 * 0.24).round() as i32).max(52);
            let split_x = match img {
                Some(im) => refine_horizontal_split_x(im, r.bbox, est_x, est_x - margin, est_x + margin),
                None => est_x.clamp(r.bbox.x + 12, (r.bbox.right() - 12).max(r.bbox.x + 12)),
            };
            let (ly1, ly2, ry1, ry2) = if let Some(im) = img {
                let bg_luma = sample_box_bg_stats(im, r.bbox).0;
                let (a1, a2) = tight_ink_y_span(im, r.bbox, r.bbox.x, split_x, bg_luma);
                let (b1, b2) = tight_ink_y_span(im, r.bbox, split_x, r.bbox.right(), bg_luma);
                (a1, a2, b1, b2)
            } else {
                // Without pixel data, if the left half sits directly under a shorter stacked line,
                // inherit its line height so e.g. `TONIGHT?` merges cleanly with `FOR DINNER`.
                let left_end = split_x;
                let stacked_h = regions
                    .iter()
                    .enumerate()
                    .filter(|&(j, nb)| {
                        j != idx
                            && r.bbox.y - nb.bbox.bottom() >= -6
                            && r.bbox.y - nb.bbox.bottom() <= 24
                            && nb.bbox.height * 3 < r.bbox.height * 2
                            && (nb.bbox.right().min(left_end) - nb.bbox.x.max(r.bbox.x))
                                >= ((left_end - r.bbox.x).min(nb.bbox.width) / 2)
                    })
                    .map(|(_, nb)| nb.bbox.height)
                    .max();
                let ly2 = stacked_h
                    .map(|h| (r.bbox.y + h + 4).min(r.bbox.bottom()))
                    .unwrap_or(r.bbox.bottom());
                (r.bbox.y, ly2, r.bbox.y, r.bbox.bottom())
            };
            let left_w = (split_x - r.bbox.x).max(10);
            let right_w = (r.bbox.right() - split_x).max(10);
            let mut left_reg = (*r).clone();
            left_reg.id = format!("{}-a", r.id);
            left_reg.text = left_txt;
            left_reg.bbox = BBox::new(r.bbox.x, ly1, left_w, (ly2 - ly1).max(10));
            left_reg.block_id = None;

            let mut right_reg = (*r).clone();
            right_reg.id = format!("{}-b", r.id);
            right_reg.text = right_txt;
            right_reg.bbox = BBox::new(split_x, ry1, right_w, (ry2 - ry1).max(10));
            right_reg.block_id = None;

            let sid = next_split_id;
            next_split_id += 1;
            out_regions.push(left_reg);
            out_origins.push(Some(sid));
            out_regions.push(right_reg);
            out_origins.push(Some(sid));
            continue;
        }

        // Rule B: Wide line (`w >= 260, h <= 48`) that overhangs >= 115px past an ASYMMETRICALLY
        // flush-side stacked neighbor column (both an `above` AND a `below` neighbor confined to
        // one horizontal side, NOT a centered 3-line paragraph whose middle line is wider on both
        // sides like `WHEN SHE / ASKED WITH A WORRIED / EXPRESSION,`), such as
        // `"T'S TOO LATESHOULD I EAT"` colliding with `"WHAT"` above & `"FOR DINNER"` below.
        if r.bbox.width >= 260 && r.bbox.height <= 48 && cleaned.len() >= 14 {
            let mut above_right: Vec<BBox> = Vec::new();
            let mut below_right: Vec<BBox> = Vec::new();
            let mut above_left: Vec<BBox> = Vec::new();
            let mut below_left: Vec<BBox> = Vec::new();

            for (j, nb) in regions.iter().enumerate() {
                if j == idx {
                    continue;
                }
                let min_h = r.bbox.height.min(nb.bbox.height).max(8) as f64;
                let max_h = r.bbox.height.max(nb.bbox.height).max(8) as f64;
                if max_h / min_h > 1.50 {
                    continue;
                }
                let gap_above = r.bbox.y - nb.bbox.bottom();
                let gap_below = nb.bbox.y - r.bbox.bottom();
                let is_above = gap_above >= -6 && gap_above <= (r.bbox.height as f64 * 1.35) as i32;
                let is_below = gap_below >= -6 && gap_below <= (r.bbox.height as f64 * 1.35) as i32;
                if !is_above && !is_below {
                    continue;
                }
                let x_ov = nb.bbox.right().min(r.bbox.right()) - nb.bbox.x.max(r.bbox.x);
                if x_ov <= 20 {
                    continue;
                }
                // Flush-right column (left overhang ONLY): `nb` starts >= 115px right of `r.x` AND
                // stays near `r.right()` (not symmetrically inset on the right like a centered line!)
                if nb.bbox.x >= r.bbox.x + 115 && (r.bbox.right() - nb.bbox.right()) <= 60 {
                    if is_above {
                        above_right.push(nb.bbox);
                    }
                    if is_below {
                        below_right.push(nb.bbox);
                    }
                } else if nb.bbox.right() <= r.bbox.right() - 115 && (nb.bbox.x - r.bbox.x) <= 60 {
                    // Flush-left column (right overhang ONLY)
                    if is_above {
                        above_left.push(nb.bbox);
                    }
                    if is_below {
                        below_left.push(nb.bbox);
                    }
                }
            }

            let overhang_split_col = if !above_right.is_empty() && !below_right.is_empty() {
                let col_left = above_right
                    .iter()
                    .chain(below_right.iter())
                    .map(|b| b.x)
                    .min()
                    .unwrap_or(r.bbox.x + 120);
                let col_right = above_right
                    .iter()
                    .chain(below_right.iter())
                    .map(|b| b.right())
                    .max()
                    .unwrap_or(r.bbox.right());
                let col_cx = (col_left + col_right) as f64 * 0.5;
                // Must be genuinely off-center relative to `r` (rejects centered paragraphs!)
                let off_center = (col_cx - r.bbox.center_x()).abs() >= 65.0;
                // Ensure no text sits directly above or below the left overhang
                let left_has_stack = regions.iter().enumerate().any(|(j, nb)| {
                    if j == idx {
                        return false;
                    }
                    let y_near = (r.bbox.y - nb.bbox.bottom()).abs() <= r.bbox.height * 2
                        || (nb.bbox.y - r.bbox.bottom()).abs() <= r.bbox.height * 2;
                    y_near && nb.bbox.x < col_left - 24 && nb.bbox.right() > r.bbox.x
                });
                if off_center && !left_has_stack {
                    Some((col_left - 62, col_left + 8, col_left - 28))
                } else {
                    None
                }
            } else if !above_left.is_empty() && !below_left.is_empty() {
                let col_left = above_left
                    .iter()
                    .chain(below_left.iter())
                    .map(|b| b.x)
                    .min()
                    .unwrap_or(r.bbox.x);
                let col_right = above_left
                    .iter()
                    .chain(below_left.iter())
                    .map(|b| b.right())
                    .max()
                    .unwrap_or(r.bbox.right() - 120);
                let col_cx = (col_left + col_right) as f64 * 0.5;
                let off_center = (col_cx - r.bbox.center_x()).abs() >= 65.0;
                let right_has_stack = regions.iter().enumerate().any(|(j, nb)| {
                    if j == idx {
                        return false;
                    }
                    let y_near = (r.bbox.y - nb.bbox.bottom()).abs() <= r.bbox.height * 2
                        || (nb.bbox.y - r.bbox.bottom()).abs() <= r.bbox.height * 2;
                    y_near && nb.bbox.right() > col_right + 24 && nb.bbox.x < r.bbox.right()
                });
                if off_center && !right_has_stack {
                    Some((col_right - 8, col_right + 62, col_right + 28))
                } else {
                    None
                }
            } else {
                None
            };

            if let Some((wx1, wx2, est_x)) = overhang_split_col {
                let split_x = match img {
                    Some(im) => refine_horizontal_split_x(im, r.bbox, est_x, wx1, wx2),
                    None => est_x.clamp(r.bbox.x + 20, r.bbox.right() - 20),
                };
                let frac = ((split_x - r.bbox.x) as f64 / r.bbox.width.max(1) as f64).clamp(0.15, 0.85);
                let target_char = (frac * cleaned.len() as f64).round() as usize;
                if let Some((left_txt, right_txt)) = split_ascii_text_near(&cleaned, target_char) {
                    let left_w = (split_x - r.bbox.x).max(12);
                    let right_w = (r.bbox.right() - split_x).max(12);
                    let mut left_reg = (*r).clone();
                    left_reg.id = format!("{}-a", r.id);
                    left_reg.text = left_txt;
                    left_reg.bbox = BBox::new(r.bbox.x, r.bbox.y, left_w, r.bbox.height);
                    left_reg.block_id = None;

                    let mut right_reg = (*r).clone();
                    right_reg.id = format!("{}-b", r.id);
                    right_reg.text = right_txt;
                    right_reg.bbox = BBox::new(split_x, r.bbox.y, right_w, r.bbox.height);
                    right_reg.block_id = None;

                    let sid = next_split_id;
                    next_split_id += 1;
                    out_regions.push(left_reg);
                    out_origins.push(Some(sid));
                    out_regions.push(right_reg);
                    out_origins.push(Some(sid));
                    continue;
                }
            }
        }

        out_regions.push((*r).clone());
        out_origins.push(None);
    }

    (out_regions, out_origins)
}

fn group_ocr_regions_inner(
    regions: &[OcrRegion],
    img: Option<&RgbImage>,
    cfg: &GroupingConfig,
) -> Vec<DialogueGroup> {
    let raw_filtered: Vec<&OcrRegion> = regions
        .iter()
        .filter(|r| {
            if r.bbox.y + r.bbox.height < cfg.min_y {
                return false;
            }
            let cleaned = clean_ocr_fragment(&r.text);
            if cleaned.is_empty() || garbage_sfx_regex().is_match(&cleaned) {
                return false;
            }
            let alnum = substantive_char_count(&cleaned);
            if alnum == 0 {
                return false;
            }
            // Drop isolated 1-char low-confidence artwork noise, while preserving real 1-syllable
            // Korean/Japanese/Chinese replies inside speech bubbles (e.g. `짝!`, `뭐,`, `왜.`, `자.`).
            if alnum == 1 && r.confidence < 0.85 {
                let is_cjk = cleaned.chars().any(is_hangul_or_cjk_char);
                let has_dialogue_punct = cleaned
                    .chars()
                    .any(|c| matches!(c, '!' | '?' | ',' | '.' | '…' | '~'));
                let keep_cjk_bubble = is_cjk
                    && r.confidence >= cfg.min_confidence
                    && r.bbox.height >= 24
                    && match img {
                        Some(im) => is_on_uniform_bubble_bg(im, r.bbox),
                        None => has_dialogue_punct || r.confidence >= 0.72,
                    };
                if !keep_cjk_bubble {
                    return false;
                }
            }
            r.confidence >= cfg.min_confidence
        })
        .collect();

    if raw_filtered.is_empty() {
        return Vec::new();
    }

    let (working_regions, working_origins) = split_horizontally_fused_regions(&raw_filtered, img);
    let mut order: Vec<usize> = (0..working_regions.len()).collect();
    order.sort_by_key(|&idx| reading_order_key(&working_regions[idx].bbox));
    let filtered: Vec<&OcrRegion> = order.iter().map(|&idx| &working_regions[idx]).collect();
    let split_origins: Vec<Option<usize>> = order.iter().map(|&idx| working_origins[idx]).collect();

    let n = filtered.len();
    let mut parent: Vec<usize> = (0..n).collect();

    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            parent[rb] = ra;
        }
    }

    for i in 0..n {
        let a = filtered[i];
        let a_rot = a.angle_deg.abs() > cfg.max_rotated_angle_deg;
        for j in (i + 1)..n {
            // Never immediately re-merge two halves that were explicitly split apart!
            if split_origins[i].is_some() && split_origins[i] == split_origins[j] {
                continue;
            }
            let b = filtered[j];
            let b_rot = b.angle_deg.abs() > cfg.max_rotated_angle_deg;
            // Separate strongly rotated glyphs from horizontal lines
            if a_rot != b_rot {
                continue;
            }
            let same_ctd_block = a.block_id.is_some() && a.block_id == b.block_id;
            let vert_merge = cfg.vertical_text_mode
                && should_merge_vertical_columns(&a.bbox, &b.bbox, img);
            if should_merge_lines_with_image(&a.bbox, &b.bbox, img)
                || vert_merge
                || (same_ctd_block
                    && (should_merge_same_ctd_block(&a.bbox, &b.bbox, img)
                        || (cfg.vertical_text_mode && should_merge_vertical_same_ctd(&a.bbox, &b.bbox))))
            {
                union(&mut parent, i, j);
            }
        }
    }

    let mut clusters: std::collections::BTreeMap<usize, Vec<&OcrRegion>> =
        std::collections::BTreeMap::new();
    for i in 0..n {
        let root = find(&mut parent, i);
        clusters.entry(root).or_default().push(filtered[i]);
    }

    let mut groups: Vec<DialogueGroup> = clusters
        .into_values()
        .map(|mut members| {
            let vert_count = members.iter().filter(|m| is_vertical_box(&m.bbox)).count();
            let is_vertical_cluster =
                cfg.vertical_text_mode && vert_count * 2 >= members.len().max(1);
            if is_vertical_cluster {
                // Vertical Japanese/Chinese speech bubbles read columns right-to-left, top-to-bottom.
                members.sort_by_key(|r| (std::cmp::Reverse((r.bbox.center_x() as i32) / 14), r.bbox.y));
            } else {
                members.sort_by_key(|r| reading_order_key(&r.bbox));
            }
            let mut bbox = members[0].bbox;
            let mut texts = Vec::with_capacity(members.len());
            let mut ids = Vec::with_capacity(members.len());
            let mut bboxes = Vec::with_capacity(members.len());
            let mut conf_sum = 0.0f32;

            for m in &members {
                bbox = bbox.union(&m.bbox);
                texts.push(clean_ocr_fragment(&m.text));
                ids.push(m.id.clone());
                bboxes.push(m.bbox);
                conf_sum += m.confidence;
            }

            let joined = join_dialogue_fragments(&texts);
            let avg_conf = conf_sum / (members.len() as f32);
            let is_promo = promo_regex().is_match(&joined);
            let is_sfx = substantive_char_count(&joined) <= 3
                && members.len() == 1
                && !is_promo
                && joined.is_ascii();

            DialogueGroup {
                id: String::new(), // Assigned after global reading-order sort
                text: joined,
                translation: String::new(),
                bbox,
                region_ids: ids,
                region_bboxes: bboxes,
                confidence: avg_conf,
                is_promo,
                is_sfx,
            }
        })
        .collect();

    // Suppress tiny edge-clamped partial watermark fragments like `"COMIC"` / `"COMICS"` when
    // the page already carries confirmed scanlator credits (prevents translating partial logos into "KOMIK").
    let has_any_promo = groups.iter().any(|g| g.is_promo);
    if has_any_promo {
        let img_w = img.map(|im| im.width() as i32).unwrap_or(0);
        for g in &mut groups {
            if g.is_promo {
                continue;
            }
            let lc = g.text.trim().to_ascii_lowercase();
            let is_partial_logo = matches!(lc.as_str(), "comic" | "comics" | "omics" | "scans" | "scan");
            let near_side_edge = g.bbox.x <= 80 || (img_w > 0 && g.bbox.right() >= img_w - 80);
            if is_partial_logo && g.bbox.height <= 24 && near_side_edge {
                g.is_promo = true;
                g.is_sfx = false;
            }
        }
    }

    if cfg.rtl_reading_order {
        // Japanese Manga reading order: top-to-bottom horizontal bands, right-to-left within each band
        groups.sort_by_key(|g| (g.bbox.y / 80, std::cmp::Reverse(g.bbox.right())));
    } else {
        groups.sort_by_key(|g| (g.bbox.y / 24, g.bbox.x));
    }
    for (idx, g) in groups.iter_mut().enumerate() {
        g.id = format!("bubble-{:03}", idx + 1);
    }
    groups
}

/// Decide whether two side-by-side vertical text columns belong to the same Japanese/Chinese bubble.
fn should_merge_vertical_columns(a: &BBox, b: &BBox, img: Option<&RgbImage>) -> bool {
    if !is_vertical_box(a) && !is_vertical_box(b) {
        return false;
    }
    let min_w = a.width.min(b.width).max(8) as f64;
    let max_w = a.width.max(b.width).max(8) as f64;
    if max_w / min_w > 2.6 {
        return false;
    }
    let min_h = a.height.min(b.height).max(8) as f64;
    let y_overlap = (a.bottom().min(b.bottom()) - a.y.max(b.y)) as f64;
    let x_overlap = (a.right().min(b.right()) - a.x.max(b.x)) as f64;
    let x_gap = (-x_overlap).max(0.0);

    // Side-by-side columns with strong vertical overlap and small horizontal spacing
    let side_by_side = y_overlap / min_h >= 0.35 && x_gap <= (min_w * 1.45).max(22.0);
    // Or two vertically split segments of the exact same column
    let same_col = x_overlap / min_w >= 0.45 && (-y_overlap).max(0.0) <= min_w * 1.5;
    if !side_by_side && !same_col {
        return false;
    }

    let Some(im) = img else {
        return true;
    };
    let (w, h) = im.dimensions();
    if w < 16 || h < 16 || !side_by_side {
        return true;
    }
    // Reject merging across a solid dark vertical bubble/panel outline between left & right columns
    let (left, right) = if a.x <= b.x { (a, b) } else { (b, a) };
    let gx1 = left.right().clamp(0, w as i32) as u32;
    let gx2 = right.x.clamp(0, w as i32) as u32;
    let sy1 = left.y.max(right.y).clamp(0, h as i32 - 1) as u32;
    let sy2 = left.bottom().min(right.bottom()).clamp(0, h as i32) as u32;
    if gx2 >= gx1 + 3 && sy2 > sy1 + 10 {
        let span = (sy2 - sy1) as usize;
        for x in gx1..gx2 {
            let mut dark = 0usize;
            for y in sy1..sy2 {
                let p = im.get_pixel(x, y);
                let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                if luma <= 78.0 {
                    dark += 1;
                }
            }
            if dark * 100 >= span * 72 {
                return false;
            }
        }
    }
    true
}

fn should_merge_vertical_same_ctd(a: &BBox, b: &BBox) -> bool {
    let min_w = a.width.min(b.width).max(8) as f64;
    let max_w = a.width.max(b.width).max(8) as f64;
    if max_w / min_w > 3.2 {
        return false;
    }
    let x_overlap = (a.right().min(b.right()) - a.x.max(b.x)) as f64;
    let x_gap = (-x_overlap).max(0.0);
    x_gap <= max_w * 2.2
}

/// Decide whether two OCR line boxes belong to the same speech bubble/caption.
fn should_merge_lines_edge_aware(a: &BBox, b: &BBox, img_h: Option<i32>) -> bool {
    let min_h = a.height.min(b.height).max(8) as f64;
    let max_h = a.height.max(b.height).max(8) as f64;

    // Horizontal overlap or tight horizontal proximity
    let x_overlap = (a.right().min(b.right()) - a.x.max(b.x)) as f64;
    let x_gap = (-x_overlap).max(0.0);
    let min_w = a.width.min(b.width).max(1) as f64;

    // Vertical gap between lines
    let y_overlap = (a.bottom().min(b.bottom()) - a.y.max(b.y)) as f64;
    let y_gap = (-y_overlap).max(0.0);

    // Reject distinct font scales (e.g. giant emphasis `I'M SCREWED.` h=65 vs small thought h=32).
    // Allow up to 1.75x when BOTH lines are normal-scale (`max_h <= 40`), tightly stacked, and
    // centered in the same column — handles a short last line whose bounding box is inflated by
    // a descending comma/tail (e.g. `THE SAME TIME EVERY` h=21 + `DAY,` h=32).
    // Also allow up to 3.2x when one line is truncated directly at the top/bottom strip edge
    // (`y <= 6` or `bottom >= img_h - 6`, e.g. `Du THINK` h=14 above `IT'S NORMAL FOR A` h=34).
    let normal_scale_descender_line = max_h <= 40.0
        && max_h / min_h <= 1.75
        && y_gap <= min_h * 0.70
        && x_overlap / min_w >= 0.70
        && (a.center_x() - b.center_x()).abs() <= min_w * 0.50;
    let edge_clipped_line = img_h.is_some_and(|ih| {
        let a_edge = a.y <= 6 || a.bottom() >= ih - 6;
        let b_edge = b.y <= 6 || b.bottom() >= ih - 6;
        (a_edge || b_edge)
            && max_h / min_h <= 3.2
            && y_gap <= max_h * 0.65
            && x_overlap / min_w >= 0.50
    });
    if max_h / min_h > 1.52 && !normal_scale_descender_line && !edge_clipped_line {
        return false;
    }

    // Case 1: Vertically stacked lines in the same bubble (require real overlap, not 4px corner graze,
    // and bound y_gap by `min_h * 1.15` normally, or `min_h * 1.45` for tightly centered same-scale
    // narration box paragraphs like `FOR NO REASON, / I STARTED WORRYING ABOUT HOW I SMELLED.`).
    let aligned_horizontally = x_overlap > 0.0
        && (x_overlap / min_w >= 0.30 || (a.center_x() - b.center_x()).abs() <= min_w * 0.65);
    let tightly_centered_same_scale = max_h / min_h <= 1.22
        && x_overlap / min_w >= 0.65
        && (a.center_x() - b.center_x()).abs() <= min_w * 0.25;
    let max_y_gap = if edge_clipped_line {
        max_h * 0.65
    } else if tightly_centered_same_scale {
        min_h * 1.45
    } else {
        min_h * 1.15
    };
    if aligned_horizontally && y_gap <= max_y_gap {
        return true;
    }

    // Case 2: Same horizontal line split into two fragments
    let same_row = (a.center_y() - b.center_y()).abs() <= min_h * 0.55;
    if same_row && x_gap <= min_h * 0.95 {
        return true;
    }

    false
}

fn sample_horizontal_edge_luma(img: &RgbImage, x1: i32, x2: i32, y: i32) -> f32 {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return 255.0;
    }
    let sy = y.clamp(0, h as i32 - 1) as u32;
    let sx1 = x1.clamp(0, w as i32 - 1) as u32;
    let sx2 = x2.clamp(sx1 as i32 + 1, w as i32) as u32;
    let mut lumas = Vec::with_capacity((sx2 - sx1) as usize);
    for x in sx1..sx2 {
        let p = img.get_pixel(x, sy);
        lumas.push(0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32);
    }
    if lumas.is_empty() {
        return 255.0;
    }
    lumas.sort_by(|a, b| a.total_cmp(b));
    lumas[lumas.len() / 2]
}

fn should_merge_lines_with_image(a: &BBox, b: &BBox, img: Option<&RgbImage>) -> bool {
    if !should_merge_lines_edge_aware(a, b, img.map(|im| im.height() as i32)) {
        return false;
    }
    let Some(im) = img else {
        return true;
    };
    let (w, h) = im.dimensions();
    if w < 16 || h < 16 {
        return true;
    }

    let bg_a = sample_box_bg_stats(im, *a);
    let bg_b = sample_box_bg_stats(im, *b);

    // Reject merging a pure white speech-bubble interior with a dark/saturated exterior surface
    // (e.g. dojo signboard next to speech bubble, or blue phone sender label next to white chat bubble),
    // while allowing smooth pale pastel gradient narration boxes (`luma > 205`, `|luma_diff| < 25`,
    // e.g. light-blue translucent box fading from `[203,229,245]` to `[226,238,247]`),
    // AND allowing continuous ambient text that straddles a white-gutter / dark-panel border
    // where the two facing edges BOTH already sit inside the same dark/colored panel!
    let luma_diff = (bg_a.0 - bg_b.0).abs();
    let a_white = bg_a.0 >= 232.0 && bg_a.1 <= 18.0;
    let b_white = bg_b.0 >= 232.0 && bg_b.1 <= 18.0;
    let a_colored_or_dark = bg_a.0 <= 205.0 || (bg_a.1 >= 44.0 && luma_diff >= 25.0);
    let b_colored_or_dark = bg_b.0 <= 205.0 || (bg_b.1 >= 44.0 && luma_diff >= 25.0);
    let mut continuous_straddle_dark = false;
    if (a_white && b_colored_or_dark) || (b_white && a_colored_or_dark) {
        let (top, bot) = if a.y <= b.y { (a, b) } else { (b, a) };
        let y_gap = (bot.y - top.bottom()).max(0);
        let min_h = top.height.min(bot.height).max(8) as f64;
        let max_h = top.height.max(bot.height).max(8) as f64;
        let min_w = top.width.min(bot.width).max(1) as f64;
        let ov_x1 = top.x.max(bot.x);
        let ov_x2 = top.right().min(bot.right());
        let geom_ok = y_gap <= 14
            && max_h / min_h <= 1.35
            && (top.center_x() - bot.center_x()).abs() <= min_w * 0.30
            && ov_x2 > ov_x1 + 16;
        let (same_dark, same_white) = if geom_ok {
            let top_facing = sample_horizontal_edge_luma(im, ov_x1, ov_x2, top.bottom() - 1);
            let bot_facing = sample_horizontal_edge_luma(im, ov_x1, ov_x2, bot.y);
            (
                top_facing < 195.0
                    && bot_facing < 195.0
                    && (top_facing - bot_facing).abs() <= 55.0,
                top_facing >= 220.0 && bot_facing >= 220.0,
            )
        } else {
            (false, false)
        };
        continuous_straddle_dark = same_dark;
        if !same_dark && !same_white {
            return false;
        }
    }

    // Check horizontally separated boxes (same row) for a dark vertical bubble/panel outline between them
    let (left, right) = if a.x <= b.x { (a, b) } else { (b, a) };
    let gap_x1 = left.right().clamp(0, w as i32) as u32;
    let gap_x2 = right.x.clamp(0, w as i32) as u32;
    if gap_x2 >= gap_x1 + 2 {
        let sy1 = left.y.max(right.y).clamp(0, h as i32 - 1) as u32;
        let sy2 = left.bottom().min(right.bottom()).clamp(0, h as i32) as u32;
        if sy2 > sy1 + 8 {
            let span = (sy2 - sy1) as usize;
            let both_dark_bubble = bg_a.0 <= 90.0 && bg_b.0 <= 90.0;
            if !both_dark_bubble {
                for x in gap_x1..gap_x2 {
                    let mut dark = 0usize;
                    for y in sy1..sy2 {
                        let p = im.get_pixel(x, y);
                        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                        if luma <= 78.0 {
                            dark += 1;
                        }
                    }
                    if dark * 100 >= span * 65 {
                        return false;
                    }
                }
            }
        }
    }

    // Check vertically separated boxes for a panel/bubble barrier between them
    let (top, bot) = if a.y <= b.y { (a, b) } else { (b, a) };
    let gap_y1 = top.bottom().clamp(0, h as i32) as u32;
    let gap_y2 = bot.y.clamp(0, h as i32) as u32;
    if gap_y2 >= gap_y1 + 4 {
        let both_dark_bubble = (bg_a.0 <= 90.0 && bg_b.0 <= 90.0) || continuous_straddle_dark;
        // Inset by 3-4px when gap is >= 10px so thick black drop-shadows/outlines hugging
        // white-outlined letters on artwork (e.g. `AND OUR / TANGLED TONGUES...`) are never
        // mistaken for a solid horizontal panel border!
        let gap_h = gap_y2 - gap_y1;
        let fringe = if gap_h >= 14 {
            4
        } else if gap_h >= 10 {
            3
        } else {
            0
        };
        let scan_y1 = gap_y1 + fringe;
        let scan_y2 = gap_y2 - fringe;

        let ov_x1 = top.x.max(bot.x).clamp(0, w as i32 - 1) as u32;
        let ov_x2 = top.right().min(bot.right()).clamp(0, w as i32) as u32;
        let (sx1, sx2) = if ov_x2 >= ov_x1 + 14 {
            (ov_x1, ov_x2)
        } else {
            let cx = ((top.center_x() + bot.center_x()) * 0.5).round() as i32;
            ((cx - 12).clamp(0, w as i32 - 1) as u32, (cx + 12).clamp(0, w as i32) as u32)
        };
        if sx2 > sx1 + 6 && scan_y2 > scan_y1 {
            let span = (sx2 - sx1) as usize;
            if both_dark_bubble {
                // Inside a dark speech bubble, the interior gap between lines IS dark —
                // only split if there is a bright white gutter/outline barrier separating two dark bubbles.
                for y in scan_y1..scan_y2 {
                    let mut bright = 0usize;
                    for x in sx1..sx2 {
                        let p = im.get_pixel(x, y);
                        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                        if luma >= 200.0 {
                            bright += 1;
                        }
                    }
                    if bright * 100 >= span * 72 {
                        return false;
                    }
                }
            } else {
                for y in scan_y1..scan_y2 {
                    let mut dark = 0usize;
                    for x in sx1..sx2 {
                        let p = im.get_pixel(x, y);
                        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                        if luma <= 78.0 {
                            dark += 1;
                        }
                    }
                    if dark * 100 >= span * 72 {
                        // Solid dark panel border or bubble outline between the two lines!
                        return false;
                    }
                }
            }
        }
    }

    true
}

/// Sample median (luma, chroma_spread) on the 3px perimeter around `b` (rough local backdrop).
fn sample_box_bg_stats(img: &RgbImage, b: BBox) -> (f32, f32) {
    let (w, h) = img.dimensions();
    let r = b.expand(3, 3, w, h);
    let mut lumas = Vec::new();
    let mut spreads = Vec::new();
    let mut push_px = |x: u32, y: u32| {
        if x < w && y < h {
            let p = img.get_pixel(x, y);
            let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            let spread = (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) as f32;
            lumas.push(luma);
            spreads.push(spread);
        }
    };
    for x in (r.x as u32)..(r.right() as u32).min(w) {
        push_px(x, r.y as u32);
        push_px(x, (r.bottom() - 1).max(0) as u32);
    }
    for y in (r.y as u32)..(r.bottom() as u32).min(h) {
        push_px(r.x as u32, y);
        push_px((r.right() - 1).max(0) as u32, y);
    }
    if lumas.is_empty() {
        return (255.0, 0.0);
    }
    lumas.sort_by(|a, b| a.total_cmp(b));
    spreads.sort_by(|a, b| a.total_cmp(b));
    (lumas[lumas.len() / 2], spreads[spreads.len() / 2])
}

/// Join stacked fragments cleanly, rejoining hyphenated line breaks (`someth-` + `ing`)
/// and joining CJK (Japanese/Chinese) fragments directly without artificial ASCII spaces.
fn join_dialogue_fragments(parts: &[String]) -> String {
    let mut out = String::new();
    for part in parts {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(p);
        } else if out.ends_with('-')
            && !out.ends_with("--")
            && p.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        {
            out.pop();
            out.push_str(p);
        } else if out.chars().last().is_some_and(is_cjk_no_space_char)
            || p.chars().next().is_some_and(is_cjk_no_space_char)
        {
            out.push_str(p);
        } else {
            out.push(' ');
            out.push_str(p);
        }
    }
    out
}

/// When Comic Text Detector (`blk` head) assigns two OCR lines to the exact same neural
/// dialogue block, allow slightly wider line spacing and emphasis font-height differences
/// ONLY when two lines are strongly vertically centered inside a light speech bubble
/// (e.g. bold shout line + normal line inside one bubble). For off-axis columns or scattered
/// thoughts on dark/open panels, enforce strict scale & alignment bounds so separate phrases
/// never collapse into one mega-block.
fn should_merge_same_ctd_block(a: &BBox, b: &BBox, img: Option<&RgbImage>) -> bool {
    let min_h = a.height.min(b.height).max(8) as f64;
    let max_h = a.height.max(b.height).max(8) as f64;
    let min_w = a.width.min(b.width).max(1) as f64;
    let x_overlap = (a.right().min(b.right()) - a.x.max(b.x)) as f64;
    let x_gap = (-x_overlap).max(0.0);
    let y_overlap = (a.bottom().min(b.bottom()) - a.y.max(b.y)) as f64;
    let y_gap = (-y_overlap).max(0.0);

    let strongly_centered = x_overlap > 0.0
        && x_overlap / min_w >= 0.55
        && (a.center_x() - b.center_x()).abs() <= min_w * 0.40;
    let same_row_close =
        (a.center_y() - b.center_y()).abs() <= min_h * 0.55 && x_gap <= min_h * 0.95;

    if !strongly_centered && !same_row_close {
        if x_overlap <= 0.0 || x_overlap / min_w < 0.30 {
            return false;
        }
        if max_h / min_h > 1.52 || y_gap > min_h * 1.15 {
            return false;
        }
    } else if max_h / min_h > 3.2 || y_gap > max_h * 1.9 {
        return false;
    }

    let Some(im) = img else {
        return true;
    };
    let (w, h) = im.dimensions();
    if w < 16 || h < 16 {
        return true;
    }

    let bg_a = sample_box_bg_stats(im, *a);
    let bg_b = sample_box_bg_stats(im, *b);
    let both_dark_bubble = bg_a.0 <= 90.0 && bg_b.0 <= 90.0;
    if both_dark_bubble && (max_h / min_h > 1.55 || y_gap > min_h * 1.20) {
        return false;
    }

    let (top, bot) = if a.y <= b.y { (a, b) } else { (b, a) };
    let gap_y1 = top.bottom().clamp(0, h as i32) as u32;
    let gap_y2 = bot.y.clamp(0, h as i32) as u32;
    if gap_y2 >= gap_y1 + 4 {
        let gap_h = gap_y2 - gap_y1;
        let fringe = if gap_h >= 14 {
            4
        } else if gap_h >= 10 {
            3
        } else {
            0
        };
        let scan_y1 = gap_y1 + fringe;
        let scan_y2 = gap_y2 - fringe;
        let ov_x1 = top.x.max(bot.x).clamp(0, w as i32 - 1) as u32;
        let ov_x2 = top.right().min(bot.right()).clamp(0, w as i32) as u32;
        let (sx1, sx2) = if ov_x2 >= ov_x1 + 14 {
            (ov_x1, ov_x2)
        } else {
            let cx = ((top.center_x() + bot.center_x()) * 0.5).round() as i32;
            (
                (cx - 12).clamp(0, w as i32 - 1) as u32,
                (cx + 12).clamp(0, w as i32) as u32,
            )
        };
        if sx2 > sx1 + 6 && scan_y2 > scan_y1 {
            let span = (sx2 - sx1) as usize;
            if both_dark_bubble {
                for y in scan_y1..scan_y2 {
                    let mut bright = 0usize;
                    for x in sx1..sx2 {
                        let p = im.get_pixel(x, y);
                        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                        if luma >= 200.0 {
                            bright += 1;
                        }
                    }
                    if bright * 100 >= span * 72 {
                        return false;
                    }
                }
            } else {
                for y in scan_y1..scan_y2 {
                    let mut dark = 0usize;
                    for x in sx1..sx2 {
                        let p = im.get_pixel(x, y);
                        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                        if luma <= 78.0 {
                            dark += 1;
                        }
                    }
                    if dark * 100 >= span * 72 {
                        return false;
                    }
                }
            }
        }
        if gap_y2 >= gap_y1 + 10 {
            let luma_diff = (bg_a.0 - bg_b.0).abs();
            let a_white = bg_a.0 >= 232.0 && bg_a.1 <= 18.0;
            let b_white = bg_b.0 >= 232.0 && bg_b.1 <= 18.0;
            let a_colored_or_dark = bg_a.0 <= 208.0 || (bg_a.1 >= 44.0 && luma_diff >= 25.0);
            let b_colored_or_dark = bg_b.0 <= 208.0 || (bg_b.1 >= 44.0 && luma_diff >= 25.0);
            if (a_white && b_colored_or_dark) || (b_white && a_colored_or_dark) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: &str, text: &str, x: i32, y: i32, w: i32, h: i32) -> OcrRegion {
        OcrRegion {
            id: id.into(),
            text: text.into(),
            confidence: 0.95,
            bbox: BBox::new(x, y, w, h),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        }
    }

    #[test]
    fn groups_stacked_lines_and_keeps_separate_bubbles() {
        let regions = vec![
            mk("1", "ARE YOU", 100, 100, 110, 24),
            mk("2", "SERIOUS?", 95, 130, 120, 24),
            mk("3", "NO WAY!", 450, 380, 110, 24),
        ];
        let groups = group_ocr_regions(&regions, &GroupingConfig::default());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].text, "ARE YOU SERIOUS?");
        assert_eq!(groups[1].text, "NO WAY!");
    }

    #[test]
    fn same_ctd_block_unifies_mixed_emphasis_lines() {
        let mut r1 = mk("1", "WHAT?!", 100, 100, 140, 44);
        r1.block_id = Some(0);
        let mut r2 = mk("2", "you really did that?", 95, 162, 160, 16);
        r2.block_id = Some(0);
        let groups = group_ocr_regions(&[r1, r2], &GroupingConfig::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].text, "WHAT?! you really did that?");
    }

    #[test]
    fn preserves_scattered_dark_panel_phrases_and_splits_glued_lines() {
        // Reproduces My Experience ch.1 strip 003 dark panel (y=2848..3540):
        // 8 distinct scattered phrases including horizontally fused `T'S TOO LATESHOULD I EAT`
        // and `TONIGHT?I'M SCREWED.`. Must stay 8 separate phrases, NOT collapse into 2!
        let regions = vec![
            mk("12", "I'M", 26, 2876, 92, 78),
            mk("24", "SCREWED.", 29, 2983, 320, 65),
            mk("21", "I THINK IT'S", 301, 2894, 174, 32),
            mk("23", "OVER.", 345, 2937, 84, 34),
            mk("18", "IS THERE...", 541, 2848, 156, 32),
            mk("20", "....STILL A", 545, 2890, 150, 32),
            mk("22", "CHANCE?", 552, 2932, 132, 32),
            mk("25", "THE VERY FIRST", 444, 3036, 228, 29),
            mk("27", "THOUGHT THAT CAME", 402, 3076, 308, 31),
            mk("29", "TO MIND WAS.", 452, 3118, 204, 31),
            mk("26", "WHAT", 272, 3078, 79, 33),
            mk("28", "T'S TOO LATESHOULD I EAT", 19, 3120, 384, 34),
            mk("30", "FOR DINNER", 236, 3158, 160, 32),
            mk("31", "TONIGHT?I'M SCREWED.", 240, 3197, 466, 64),
            mk("32", "THE SECOND THOUGHT", 352, 3296, 280, 31),
            mk("33", "THAT CAME TO MIND", 365, 3335, 252, 31),
            mk("34", "WAS.", 460, 3374, 70, 30),
            mk("35", "I HAVE NOT DONE A", 408, 3425, 252, 31),
            mk("36", "SINGLE THING RIGHT.", 396, 3466, 298, 32),
        ];
        let groups = group_ocr_regions(&regions, &GroupingConfig::default());
        let texts: Vec<&str> = groups.iter().map(|g| g.text.as_str()).collect();
        assert!(texts.contains(&"I'M SCREWED."), "missing big I'M SCREWED.: {texts:?}");
        assert!(texts.contains(&"I THINK IT'S OVER."), "missing I THINK IT'S OVER.: {texts:?}");
        assert!(texts.contains(&"T'S TOO LATE"), "missing split T'S TOO LATE: {texts:?}");
        assert!(
            texts.contains(&"WHAT SHOULD I EAT FOR DINNER TONIGHT?"),
            "missing WHAT SHOULD I EAT FOR DINNER TONIGHT?: {texts:?}"
        );
        assert!(
            texts.contains(&"THE VERY FIRST THOUGHT THAT CAME TO MIND WAS."),
            "missing THE VERY FIRST...: {texts:?}"
        );
        let screwed_count = texts.iter().filter(|&&t| t == "I'M SCREWED.").count();
        assert_eq!(screwed_count, 2, "expected BOTH big I'M SCREWED. phrases separate: {texts:?}");
        assert!(
            groups.len() >= 8,
            "expected >= 8 separate phrases on dark panel, got {}: {texts:?}",
            groups.len()
        );
    }

    #[test]
    fn reading_order_respects_row_bucket() {
        // Right word is 4px higher than left word (tilted scan) — must still read left-to-right!
        let regions = vec![
            mk("r", "RIGHT?", 200, 98, 90, 24),
            mk("l", "WEEK,", 100, 102, 85, 24),
        ];
        let groups = group_ocr_regions(&regions, &GroupingConfig::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].text, "WEEK, RIGHT?");
    }

    #[test]
    fn separates_strongly_rotated_glyphs() {
        let mut rot = mk("rot", "BOOM", 100, 130, 110, 26);
        rot.angle_deg = 45.0;
        let horiz = mk("h", "HELLO", 100, 100, 110, 24);
        let groups = group_ocr_regions(&[horiz, rot], &GroupingConfig::default());
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn dark_panel_border_prevents_cross_panel_merge_and_suppresses_edge_comic() {
        let mut img = RgbImage::from_pixel(400, 300, image::Rgb([255, 255, 255]));
        // Horizontal black panel border at y=134..137, cyan panel below
        for y in 134..137 {
            for x in 0..400 {
                img.put_pixel(x, y, image::Rgb([15, 15, 15]));
            }
        }
        for y in 137..300 {
            for x in 0..400 {
                img.put_pixel(x, y, image::Rgb([130, 210, 215]));
            }
        }
        let regions = vec![
            mk("top", "SOMETIMES TOO, HAHA.", 80, 100, 180, 24),
            mk("bot", "UNNIE! LET'S PLAY!", 82, 144, 175, 24),
            mk("wm1", "RINKOCOMICS.COM", 40, 10, 130, 20),
            mk("wm2", "COMIC", 30, 220, 75, 14),
        ];
        let groups = group_ocr_regions_with_image(&regions, &img, &GroupingConfig::default());
        // Must NOT merge top + bot across dark panel line
        let non_promo: Vec<_> = groups.iter().filter(|g| !g.is_promo).collect();
        assert_eq!(non_promo.len(), 2, "expected 2 separate bubbles, got {:?}", non_promo);
        // Edge-clamped "COMIC" must be marked promo on a credited page
        let comic_grp = groups.iter().find(|g| g.text == "COMIC").unwrap();
        assert!(comic_grp.is_promo);
    }

    #[test]
    fn merges_stacked_lines_inside_dark_speech_bubble() {
        // Reproduces Psycho Apartment ch.8 strip 006: white text inside a solid black bubble.
        // The dark gap between lines MUST NOT be treated as a panel border!
        let mut img = RgbImage::from_pixel(500, 400, image::Rgb([240, 240, 240]));
        for y in 60..320 {
            for x in 100..420 {
                img.put_pixel(x, y, image::Rgb([14, 14, 16]));
            }
        }
        let regions = vec![
            mk("l1", "I'VE COME", 160, 120, 196, 35),
            mk("l2", "TO RETURN", 154, 174, 212, 32),
            mk("l3", "THESE.", 202, 227, 125, 34),
        ];
        let groups = group_ocr_regions_with_image(&regions, &img, &GroupingConfig::default());
        assert_eq!(groups.len(), 1, "dark bubble lines must merge into 1 group, got {:?}", groups);
        assert_eq!(groups[0].text, "I'VE COME TO RETURN THESE.");
    }

    #[test]
    fn japanese_vertical_columns_merge_rtl_without_spaces() {
        let regions = vec![
            // Bubble on the RIGHT (should be bubble-001 in RTL mode), two vertical columns:
            // right column = "お兄ちゃん", left column = "待って！"
            mk("c1", "お兄ちゃん", 520, 100, 26, 130),
            mk("c2", "待って！", 482, 105, 26, 120),
            // Bubble on the LEFT (should be bubble-002 in RTL mode)
            mk("c3", "どうしたの？", 160, 110, 26, 135),
        ];
        let cfg = GroupingConfig {
            rtl_reading_order: true,
            vertical_text_mode: true,
            ..Default::default()
        };
        let groups = group_ocr_regions(&regions, &cfg);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].id, "bubble-001");
        assert_eq!(groups[0].text, "お兄ちゃん待って！");
        assert_eq!(groups[1].id, "bubble-002");
        assert_eq!(groups[1].text, "どうしたの？");
    }

    #[test]
    fn keeps_one_syllable_korean_speech_bubbles_on_uniform_bg() {
        // White speech bubbles around `짝!` (conf=0.718, h=58) and `뭐,` (conf=0.625, h=54)
        // plus noisy striped artwork around `죄!` (conf=0.745, h=58) and ASCII `l` (conf=0.727).
        let mut img = RgbImage::from_pixel(600, 600, image::Rgb([120, 140, 180]));
        // Draw noisy artwork texture at top-left (y 0..200)
        for y in 0..200u32 {
            for x in 0..200u32 {
                let v = if (x + y) % 4 < 2 { 40 } else { 210 };
                img.put_pixel(x, y, image::Rgb([v, (v / 2) as u8, 160]));
            }
        }
        // Draw white speech bubble 1 at (200..360, 200..340)
        for y in 200..340u32 {
            for x in 200..360u32 {
                img.put_pixel(x, y, image::Rgb([255, 255, 255]));
            }
        }
        // Draw white speech bubble 2 at (100..260, 400..540)
        for y in 400..540u32 {
            for x in 100..260u32 {
                img.put_pixel(x, y, image::Rgb([255, 255, 255]));
            }
        }
        let mk_conf = |id: &str, text: &str, x: i32, y: i32, w: i32, h: i32, conf: f32| OcrRegion {
            id: id.into(),
            text: text.into(),
            confidence: conf,
            bbox: BBox::new(x, y, w, h),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let regions = vec![
            mk_conf("art_sfx", "죄!", 20, 40, 63, 58, 0.745),
            mk_conf("ascii_noise", "l", 240, 240, 20, 30, 0.727),
            mk_conf("kkwak", "짝!", 245, 245, 63, 58, 0.718),
            mk_conf("mwo", "뭐,", 140, 445, 78, 54, 0.625),
        ];
        let groups = group_ocr_regions_with_image(&regions, &img, &GroupingConfig::default());
        let texts: Vec<&str> = groups.iter().map(|g| g.text.as_str()).collect();
        assert_eq!(texts, vec!["짝!", "뭐,"]);
    }

    #[test]
    fn centered_three_line_paragraphs_and_pastel_or_outlined_boxes_never_split() {
        // Case 6a & 7: centered 3-line paragraphs with wide middle line MUST stay 1 group!
        let c6 = vec![
            mk("r1", "WHEN SHE", 299, 251, 208, 42),
            mk("r2", "ASKED WITH A WORRIED", 151, 324, 499, 41),
            mk("r3", "EXPRESSION", 270, 395, 261, 47),
        ];
        let g6 = group_ocr_regions(&c6, &GroupingConfig::default());
        assert_eq!(g6.len(), 1, "centered 3-line paragraph must NOT split ASKED: {:?}", g6);
        assert_eq!(g6[0].text, "WHEN SHE ASKED WITH A WORRIED EXPRESSION");

        let c7 = vec![
            mk("r1", "APPARENTLY YEWON", 207, 494, 384, 39),
            mk("r2", "STARTED A JOB-PREP STUDY GROUP", 57, 562, 685, 36),
            mk("r3", "WITH FRIENDS", 260, 626, 275, 40),
        ];
        let g7 = group_ocr_regions(&c7, &GroupingConfig::default());
        assert_eq!(g7.len(), 1, "centered 3-line paragraph must NOT split STARTED: {:?}", g7);
        assert_eq!(g7[0].text, "APPARENTLY YEWON STARTED A JOB-PREP STUDY GROUP WITH FRIENDS");

        // Case 1: tightly centered narration box with 33px paragraph break (1.27 * h)
        let c1 = vec![
            mk("r1", "FOR NO REASON", 479, 176, 165, 26),
            mk("r2", "I STARTED", 514, 235, 101, 27),
            mk("r3", "WORRYING ABOUT HOW", 447, 266, 233, 25),
            mk("r4", "I SMELLED.", 508, 296, 108, 26),
        ];
        let g1 = group_ocr_regions(&c1, &GroupingConfig::default());
        assert_eq!(g1.len(), 1, "centered narration box paragraph must merge: {:?}", g1);

        // Case 2: pale pastel light-blue gradient box (bg_a luma 223.7 spread 36 vs bg_b luma 235 spread 14)
        let mut pastel_img = RgbImage::from_pixel(500, 300, image::Rgb([235, 240, 246]));
        for y in 40..108u32 {
            for x in 40..420u32 {
                pastel_img.put_pixel(x, y, image::Rgb([203, 229, 245]));
            }
        }
        let c2 = vec![
            mk("r1", "THE WAY SHE GOT", 111, 60, 206, 30),
            mk("r2", "ABSORBED IN MOVIES", 89, 98, 253, 29),
            mk("r3", "WAS CUTE.", 155, 133, 122, 32),
        ];
        let g2 = group_ocr_regions_with_image(&c2, &pastel_img, &GroupingConfig::default());
        assert_eq!(g2.len(), 1, "pale pastel gradient box lines must merge: {:?}", g2);

        // Case 5: white letters with 2px black drop-shadow fringe on red artwork MUST still merge
        let mut art_img = RgbImage::from_pixel(720, 300, image::Rgb([180, 90, 90]));
        for x in 145..671u32 {
            for dy in 0..2u32 {
                art_img.put_pixel(x, 87 + dy, image::Rgb([15, 15, 15]));
                art_img.put_pixel(x, 147 + dy, image::Rgb([15, 15, 15]));
            }
        }
        let c5 = vec![
            mk("r1", "AND OUR", 320, 43, 172, 44),
            mk("r2", "TANGLED TONGUES FELT SOFT", 145, 107, 526, 40),
            mk("r3", "AND WARM.", 296, 169, 213, 42),
        ];
        let g5 = group_ocr_regions_with_image(&c5, &art_img, &GroupingConfig::default());
        assert_eq!(g5.len(), 1, "outlined artwork 3-line sentence must merge cleanly: {:?}", g5);
        assert_eq!(g5[0].text, "AND OUR TANGLED TONGUES FELT SOFT AND WARM.");
    }

    #[test]
    fn ch5_descender_line_divascans_promo_and_panel_straddle_merge() {
        // Case 1: `THE SAME TIME EVERY` (h=21) + `DAY,` (h=32, ratio=1.524 due to descending comma)
        let c1 = vec![
            mk("r1", "SHE'D COME IN AT ALMOST", 232, 6427, 250, 21),
            mk("r2", "THE SAME TIME EVERY", 244, 6457, 227, 21),
            mk("r3", "DAY,", 335, 6487, 47, 32),
        ];
        let g1 = group_ocr_regions(&c1, &GroupingConfig::default());
        assert_eq!(g1.len(), 1, "DAY, descender line must merge into parent bubble: {:?}", g1);
        assert_eq!(g1[0].text, "SHE'D COME IN AT ALMOST THE SAME TIME EVERY DAY,");

        // Case 2 & 4: Divascansorg and QR promo card anchors flagged is_promo
        let c2 = vec![
            mk("p1", "Divascansorg", 526, 9658, 236, 55),
            mk("p2", "FIND US!", 340, 3250, 120, 28),
            mk("p3", "THROUGH SCANNING THE", 280, 3300, 240, 24),
            mk("p4", "FOLLOWING OR CODE", 290, 3330, 220, 24),
            mk("p5", "OUR CURRENT LINKIS:", 290, 3380, 220, 24),
            mk("p6", "DIVATOON.COM", 300, 3420, 200, 28),
            mk("p7", "SCAN ME!", 340, 3550, 120, 26),
        ];
        let g2 = group_ocr_regions(&c2, &GroupingConfig::default());
        assert!(g2.iter().all(|g| g.is_promo), "all Divascans/Divatoon QR promo lines must be is_promo: {:?}", g2);

        // Case 5: Panel-border-straddling ambient text (`I was / only curious, so / don't worry too`
        // spanning white gutter y<150 into dark night panel y>=150 + `much about it.` at y=165)
        let mut straddle_img = RgbImage::from_pixel(300, 260, image::Rgb([254, 254, 254]));
        for y in 150..260u32 {
            for x in 0..300u32 {
                straddle_img.put_pixel(x, y, image::Rgb([58, 72, 92]));
            }
        }
        let c5 = vec![
            mk("s1", "I was", 100, 79, 60, 24),
            mk("s2", "only curious, so", 60, 108, 140, 24),
            mk("s3", "don't worry too", 60, 137, 145, 26), // straddles y=150 border (white top, dark bottom)
            mk("s4", "much about it.", 62, 165, 140, 27), // sits inside dark panel
        ];
        let g5 = group_ocr_regions_with_image(&c5, &straddle_img, &GroupingConfig::default());
        assert_eq!(g5.len(), 1, "panel-straddling 4-line text must merge into 1 group: {:?}", g5);
        assert_eq!(g5[0].text, "I was only curious, so don't worry too much about it.");

        // Edge-clipped top line (In Her Eyes Ch. 9 strip 007: `Du THINK` h=14 at y=2 + `IT'S NORMAL FOR A` h=34 at y=21)
        let edge_img = RgbImage::from_pixel(720, 300, image::Rgb([255, 255, 255]));
        let c_edge = vec![
            mk("e1", "Du THINK", 431, 2, 141, 14),
            mk("e2", "IT'S NORMAL FOR A", 298, 21, 319, 34),
            mk("e3", "TEACHER TO TAKE A", 298, 58, 321, 26),
        ];
        let g_edge = group_ocr_regions_with_image(&c_edge, &edge_img, &GroupingConfig::default());
        assert_eq!(g_edge.len(), 1, "edge-clipped top line must merge into bubble: {:?}", g_edge);
    }
}
