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
            r"(?i)(?:luacomic\.(?:org|net|com)|nyx\s*scans?|nyxscans|mgeko|mangageko|manhuaus|kunmanga|rin[krd][oc0]\s*c?o?[nm][hi1l]?[ce]?s?|rinkocomics|rinko\s*comics?|conhics\.com|comcs\.com|ken\s*comics?|ken\s*scans?|luster\s*scans?|asura\s*scans?|thunder\s*scans?|en-thunderscans|vortex\s*scans?|mist\s*scans?|ecomix\.com|staff\s+worked\s+on\s+this\s+chapter|worked\s+on\s+this\s+chapter|read\s+(?:only\s+)?at|read\s+this\s+ser[il]es|read\s+the\s+chapter\s+on|support\s+us|your\s+support\s+means|reader\s+that\s+does\s+not\s+support|website\s*has\s*been\s*detected|continuing\s+to\s+publish|quality\s+and\s+translation|discor[do]\.gg/|dsc\.gg/|patreon\.com|\.org\b|\.com\b|\.net\b|^\s*(?:a?\s*warning!?|reach\s+out!?|rinko|rinkc|inko|rink|cs\.com|ics\.com)\s*$)",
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

fn group_ocr_regions_inner(
    regions: &[OcrRegion],
    img: Option<&RgbImage>,
    cfg: &GroupingConfig,
) -> Vec<DialogueGroup> {
    let mut filtered: Vec<&OcrRegion> = regions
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

    if filtered.is_empty() {
        return Vec::new();
    }

    filtered.sort_by_key(|r| reading_order_key(&r.bbox));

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
fn should_merge_lines(a: &BBox, b: &BBox) -> bool {
    let min_h = a.height.min(b.height).max(8) as f64;
    let max_h = a.height.max(b.height).max(8) as f64;
    // Reject vastly different font scales (e.g., giant SFX vs tiny dialogue)
    if max_h / min_h > 2.3 {
        return false;
    }

    // Horizontal overlap or tight horizontal proximity
    let x_overlap = (a.right().min(b.right()) - a.x.max(b.x)) as f64;
    let x_gap = (-x_overlap).max(0.0);
    let min_w = a.width.min(b.width).max(1) as f64;

    // Vertical gap between lines
    let y_overlap = (a.bottom().min(b.bottom()) - a.y.max(b.y)) as f64;
    let y_gap = (-y_overlap).max(0.0);

    // Case 1: Vertically stacked lines in the same bubble
    let aligned_horizontally = x_overlap > -min_h * 0.45
        && (x_overlap / min_w >= 0.25 || (a.center_x() - b.center_x()).abs() <= min_w * 0.75);
    if aligned_horizontally && y_gap <= max_h * 1.15 {
        return true;
    }

    // Case 2: Same horizontal line split into two fragments
    let same_row = (a.center_y() - b.center_y()).abs() <= min_h * 0.55;
    if same_row && x_gap <= min_h * 1.1 {
        return true;
    }

    false
}

fn should_merge_lines_with_image(a: &BBox, b: &BBox, img: Option<&RgbImage>) -> bool {
    if !should_merge_lines(a, b) {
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

    // Reject merging a pure white speech-bubble interior with a dark/colored exterior surface
    // (e.g. dojo signboard next to speech bubble in B5, or blue phone sender label next to white chat bubble in A4).
    let a_white = bg_a.0 >= 232.0 && bg_a.1 <= 18.0;
    let b_white = bg_b.0 >= 232.0 && bg_b.1 <= 18.0;
    let a_colored_or_dark = bg_a.0 <= 205.0 || bg_a.1 >= 34.0;
    let b_colored_or_dark = bg_b.0 <= 205.0 || bg_b.1 >= 34.0;
    if (a_white && b_colored_or_dark) || (b_white && a_colored_or_dark) {
        return false;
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
        let both_dark_bubble = bg_a.0 <= 90.0 && bg_b.0 <= 90.0;

        let ov_x1 = top.x.max(bot.x).clamp(0, w as i32 - 1) as u32;
        let ov_x2 = top.right().min(bot.right()).clamp(0, w as i32) as u32;
        let (sx1, sx2) = if ov_x2 >= ov_x1 + 14 {
            (ov_x1, ov_x2)
        } else {
            let cx = ((top.center_x() + bot.center_x()) * 0.5).round() as i32;
            ((cx - 12).clamp(0, w as i32 - 1) as u32, (cx + 12).clamp(0, w as i32) as u32)
        };
        if sx2 > sx1 + 6 {
            let span = (sx2 - sx1) as usize;
            if both_dark_bubble {
                // Inside a dark speech bubble, the interior gap between lines IS dark —
                // only split if there is a bright white gutter/outline barrier separating two dark bubbles.
                for y in gap_y1..gap_y2 {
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
                for y in gap_y1..gap_y2 {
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
/// (e.g. bold shout line + normal line inside one speech bubble) while still blocking
/// merges across dark panel/bubble borders or light-vs-dark background switches.
fn should_merge_same_ctd_block(a: &BBox, b: &BBox, img: Option<&RgbImage>) -> bool {
    let min_h = a.height.min(b.height).max(8) as f64;
    let max_h = a.height.max(b.height).max(8) as f64;
    if max_h / min_h > 3.2 {
        return false;
    }
    let y_overlap = (a.bottom().min(b.bottom()) - a.y.max(b.y)) as f64;
    let y_gap = (-y_overlap).max(0.0);
    if y_gap > max_h * 1.9 {
        return false;
    }
    let Some(im) = img else {
        return true;
    };
    let (w, h) = im.dimensions();
    if w < 16 || h < 16 {
        return true;
    }

    let (top, bot) = if a.y <= b.y { (a, b) } else { (b, a) };
    let gap_y1 = top.bottom().clamp(0, h as i32) as u32;
    let gap_y2 = bot.y.clamp(0, h as i32) as u32;
    if gap_y2 >= gap_y1 + 4 {
        let bg_a = sample_box_bg_stats(im, *top);
        let bg_b = sample_box_bg_stats(im, *bot);
        let both_dark_bubble = bg_a.0 <= 90.0 && bg_b.0 <= 90.0;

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
        if sx2 > sx1 + 6 {
            let span = (sx2 - sx1) as usize;
            if both_dark_bubble {
                for y in gap_y1..gap_y2 {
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
                for y in gap_y1..gap_y2 {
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
            let a_white = bg_a.0 >= 232.0 && bg_a.1 <= 18.0;
            let b_white = bg_b.0 >= 232.0 && bg_b.1 <= 18.0;
            let a_colored_or_dark = bg_a.0 <= 208.0 || bg_a.1 >= 38.0;
            let b_colored_or_dark = bg_b.0 <= 208.0 || bg_b.1 >= 38.0;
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
}
