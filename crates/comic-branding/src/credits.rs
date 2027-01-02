use crate::logo_stamp::LogoStampConfig;
use comic_core::{BBox, OcrRegion, OcrResult};
use image::{Rgb, RgbImage, Rgba, RgbaImage, imageops::{self, FilterType}};
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

/// Strict credit anchor detection — fixes the production bug in `branding_v51.py` (§5.7)
/// where `"Eva scans the room carefully"` matched `eva\s*scans?` as a scanlator credit!
pub fn confirmed_credit(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    static STRONG_RE: OnceLock<Regex> = OnceLock::new();
    let strong = STRONG_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:luacomic\.(?:org|net|com)|luna\s*toons?|lunatoons|nyx\s*scans?|nyxscans|diva\s*scans?(?:\.?org|\.?com)?|diva\s*toons?(?:\.?com|\.?org)?|ivatoon\.com|mgeko|mangageko|manhuaus|kunmanga|rin[krd][oc0]\s*c?o?[nm][hi1l]?[ce]?s?|rinkocomics|rinko\s*comics?|conhics\.com|comcs\.com|mist\s*scans?|thunder\s*scans?|en-thunderscans|ecomix\.com|discor[do]\.gg/|dsc\.gg/|patreon\.com|staff\s+worked\s+on\s+this\s+chapter|worked\s+on\s+this\s+chapter|read\s+(?:only\s+)?at|read\s+this\s+ser[il]es|read\s+the\s+chapter\s+on|reader\s+that\s+does\s+not\s+support|website\s*has\s*been\s*detected|support\s+us|your\s+support\s+means|continuing\s+to\s+publish|more\s+amazing\s+ser[il]es|quality\s+and\s+translation|translated\s+by|scanlat(?:ed|ion)\s+by|join\s+our\s+discord|through\s+scanning|following\s+[qo]r\s+code|our\s+current\s+link|www\.[a-z0-9-]+\.[a-z]{2,}|\b[a-z0-9-]*(?:scans?|comics?|omics?|m[il1e]es?|toons?|manga|manhwa)\.(?:org|com|net|gg|io|to|me|tv|co|cc|xyz|site|live|club)\b)",
        )
        .unwrap()
    });
    if strong.is_match(trimmed) {
        return true;
    }

    static BRAND_RE: OnceLock<Regex> = OnceLock::new();
    let brand = BRAND_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*(?:a?\s*warning!?|eva\s*scans|mist\s*scans?|nyx\s*scans?|diva\s*scans?|diva\s*toons?|luna\s*toons?|lunatoons?|ken\s*(?:comics?|scans?)|luster\s*scans?|asura\s*scans?|vortex\s*scans?|thunder\s*scans?|thunder|scans|luacomic|flame\s*comics?|reaper\s*scans?|rinko|rinkc|rinkd|rinro|inko|rink|cs\.com|ics\.com|reach\s+out!?|find\s+us!?|scan\s+me!?)\s*[!|•·\-]*\s*$",
        )
        .unwrap()
    });
    if brand.is_match(trimmed) {
        let lc = trimmed.to_ascii_lowercase();
        if lc == "eva scans" && trimmed.starts_with("Eva s") {
            return false;
        }
        return true;
    }

    false
}

/// Recognize a source-credit-only intro page (credit banner in top 25% + no dialogue below).
pub fn is_promo_only_page(ocr: &OcrResult) -> bool {
    if ocr.regions.is_empty() {
        return false;
    }
    let height = ocr.height.max(1) as f64;
    let substantive: Vec<_> = ocr
        .regions
        .iter()
        .filter(|r| {
            r.text.chars().filter(|c| c.is_alphanumeric()).count() >= 4 && r.confidence >= 0.70
        })
        .collect();
    if substantive.is_empty() {
        return false;
    }
    let lowest = substantive
        .iter()
        .map(|r| r.bbox.bottom())
        .max()
        .unwrap_or(0) as f64;
    let has_credit = ocr.regions.iter().any(|r| confirmed_credit(&r.text));
    has_credit && lowest <= height * 0.25
}

/// Vertical bands of full-width top intro / bottom outro / mid-chapter raw scanlator credit cards.
#[derive(Debug, Clone, Default)]
pub struct CreditCardBands {
    /// If `Some(y)`, pixels `[0, y)` are a full-width raw intro credit card.
    pub intro_bottom_y: Option<u32>,
    /// If `Some(y)`, pixels `[y, height)` are a full-width raw outro credit card.
    pub outro_top_y: Option<u32>,
    /// Optional white-gutter publisher credit wipe range `[y1, y2)` right above `outro_top_y`
    /// (e.g., `이코믹스` + `ecomix.com`).
    pub pre_outro_wipe: Option<(u32, u32)>,
    /// Full-width mid-chapter QR/link promo card bands `[y1, y2)` bounded by uniform gutters
    /// with zero comic dialogue inside (e.g. `FIND US! / SCAN ME! / DIVATOON.COM`), to be
    /// physically spliced out of the strip.
    pub mid_promo_banners: Vec<(u32, u32)>,
}

fn is_floating_watermark_token(text: &str) -> bool {
    let lc = text.trim().to_ascii_lowercase();
    let compact: String = lc.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        compact.as_str(),
        "rinko"
            | "rinkc"
            | "rinkd"
            | "rinro"
            | "inko"
            | "rink"
            | "comics.com"
            | "omics.com"
            | "conhics.com"
            | "comcs.com"
            | "cs.com"
            | "ics.com"
            | "mies.com"
            | "rinkocomics.com"
    )
}

/// Returns `true` if there is genuine comic dialogue or a drawn panel band (`>= 140` non-uniform
/// non-credit rows) between `y1` and `y2`, meaning two credit anchors belong to different sections
/// rather than paragraphs inside the same intro/outro credit card.
fn has_intervening_comic_content(img: &RgbImage, ocr: &OcrResult, y1: u32, y2: u32) -> bool {
    if y2 <= y1 + 12 {
        return false;
    }
    // 1. Real non-credit dialogue sitting strictly between `y1` and `y2`?
    for r in &ocr.regions {
        let ry = r.bbox.y.max(0) as u32;
        let rb = r.bbox.bottom().max(0) as u32;
        if ry >= y1 && rb <= y2 && r.confidence >= 0.72 && !confirmed_credit(&r.text) {
            let alnum = r.text.chars().filter(|c| c.is_alphanumeric()).count();
            if alnum >= 4 {
                return true;
            }
        }
    }
    // 2. Substantial drawn artwork panel (`>= 140` non-uniform rows outside any credit box)?
    let mut non_uniform_art_rows = 0u32;
    for y in y1..y2.min(img.height()) {
        if is_full_row_uniform(img, y) {
            continue;
        }
        let covered_by_ocr = ocr.regions.iter().any(|r| {
            let ry = (r.bbox.y - 6).max(0) as u32;
            let rb = (r.bbox.bottom() + 6).max(0) as u32;
            y >= ry && y <= rb
        });
        if !covered_by_ocr {
            non_uniform_art_rows += 1;
            if non_uniform_art_rows >= 140 {
                return true;
            }
        }
    }
    false
}

fn is_dark_uniform_row(img: &RgbImage, y: u32) -> bool {
    if !is_full_row_uniform(img, y) {
        return false;
    }
    let p = img.get_pixel(img.width() / 2, y);
    (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32) < 95.0
}

/// Detect top intro and bottom outro full-width scanlator credit card bands.
/// Chains credit anchors across uniform solid black/white card spacing (never breaking
/// inside a multi-paragraph dark warning card like ThunderScans' `WARNING!` + `READ AT ...`),
/// while stopping immediately if real comic dialogue or drawn panel artwork intervenes.
pub fn detect_credit_card_bands(img: &RgbImage, ocr: &OcrResult) -> CreditCardBands {
    let mut bands = CreditCardBands::default();
    let (w, h) = img.dimensions();
    if w < 100 || h < 100 || ocr.regions.is_empty() {
        return bands;
    }

    let credit_regions: Vec<&OcrRegion> = ocr
        .regions
        .iter()
        .filter(|r| confirmed_credit(&r.text))
        .collect();
    let card_regions: Vec<&OcrRegion> = credit_regions
        .iter()
        .copied()
        .filter(|r| !is_floating_watermark_token(&r.text))
        .collect();
    if card_regions.is_empty() {
        return bands;
    }

    // 1. TOP INTRO CREDIT CARD:
    // Collect credit anchors starting near the top of the page (first anchor y < 900)
    // and chain any additional credit anchors within 650px vertically (max bottom <= 2400),
    // bridging uniform dark/white card padding as long as no comic dialogue/panel intervenes.
    // Note: compact illustrated scanlator staff banners (e.g. MistScans' `MISTSCANS` +
    // `STAFF WORKED ON THIS CHAPTER` + `Dsc.gg/...` + `MISTSCANS.TO` inside top 720px)
    // naturally contain staff names and cover art between anchors, so when `first_top.y < 160`
    // and another confirmed credit anchor lies within `y < 720` with no white gutter in between,
    // chain them directly as one unified top banner!
    let mut top_candidates: Vec<&OcrRegion> = card_regions
        .iter()
        .copied()
        .filter(|r| (r.bbox.y as u32) < 2200)
        .collect();
    top_candidates.sort_by_key(|r| r.bbox.y);
    if let Some(first_top) = top_candidates.first() {
        let chain_top = first_top.bbox.y as u32;
        if chain_top < 900 {
            let mut chain_bottom = first_top.bbox.bottom() as u32;
            let mut chain_count = 1usize;
            for r in top_candidates.iter().skip(1) {
                let ry = r.bbox.y as u32;
                let rb = r.bbox.bottom() as u32;
                let compact_staff_banner = chain_top < 180
                    && rb <= 760
                    && find_uniform_gutter_down(img, chain_bottom.saturating_add(4), ry, 18)
                        .is_none();
                let blocked = !compact_staff_banner
                    && ry > chain_bottom + 12
                    && has_intervening_comic_content(img, ocr, chain_bottom + 4, ry);
                if !blocked && ry <= chain_bottom.saturating_add(650) && rb <= 2400 {
                    chain_bottom = chain_bottom.max(rb);
                    chain_count += 1;
                } else {
                    break;
                }
            }
            if chain_count >= 2
                && chain_bottom.saturating_sub(chain_top) >= 60
                && !has_intervening_comic_content(img, ocr, 0, chain_top)
            {
                let search_end = (chain_bottom + 360).min(h);
                if let Some(mut gutter_y) =
                    find_uniform_gutter_down(img, chain_bottom.saturating_add(4), search_end, 10)
                {
                    // If the intro card itself ends with solid black padding, advance past the
                    // dark card bottom into the white webtoon gutter so zero dark stub remains.
                    let dark_limit = (gutter_y + 260).min(h);
                    while gutter_y < dark_limit && is_dark_uniform_row(img, gutter_y) {
                        gutter_y += 1;
                    }
                    bands.intro_bottom_y = Some(gutter_y.min(h));
                }
            }
        }
    }

    // 1b. Clipped top banner frame remnant (e.g. sliced bottom ~55px of a purple LunaToons.org
    // header box whose text was cut off at y=0, leaving colored header letters + a wide black
    // bottom border line followed by a clean white gutter on a credited strip).
    if bands.intro_bottom_y.is_none() && h > 400 && w >= 400 {
        let mut frame_line_y: Option<u32> = None;
        for y in 20..82u32.min(h.saturating_sub(40)) {
            let mut dark_count = 0u32;
            for x in (8..w.saturating_sub(8)).step_by(2) {
                let p = img.get_pixel(x, y);
                if p[0] < 65 && p[1] < 65 && p[2] < 65 {
                    dark_count += 1;
                }
            }
            let sampled = (w.saturating_sub(16) + 1) / 2;
            if sampled > 0 && dark_count * 100 >= sampled * 85 {
                frame_line_y = Some(y);
            }
        }
        if let Some(ly) = frame_line_y {
            let has_top_banner_ink = (0..12u32).any(|y| {
                (20..w.saturating_sub(20)).step_by(4).any(|x| {
                    let p = img.get_pixel(x, y);
                    let max_c = p[0].max(p[1]).max(p[2]);
                    let min_c = p[0].min(p[1]).min(p[2]);
                    max_c.saturating_sub(min_c) >= 38 && min_c < 200
                })
            });
            let white_gutter_below = (ly + 4..(ly + 32).min(h)).all(|y| {
                is_full_row_uniform(img, y) && {
                    let p = img.get_pixel(w / 2, y);
                    p[0] >= 242 && p[1] >= 242 && p[2] >= 242
                }
            });
            let no_ocr_inside = !ocr
                .regions
                .iter()
                .any(|r| r.bbox.y >= 0 && r.bbox.y < (ly + 12) as i32);
            if has_top_banner_ink && white_gutter_below && no_ocr_inside {
                bands.intro_bottom_y = Some((ly + 6).min(h));
            }
        }
    }

    let intro_floor = bands.intro_bottom_y.unwrap_or(0);

    // 2. BOTTOM OUTRO CREDIT CARD:
    // Collect credit anchors near the bottom of the page (within last 2400px), excluding
    // standalone `ecomix.com` publisher lines from the card anchor chain so we cleanly find
    // the gutter right above the dark outro card, then also trim `ecomix.com` above it.
    let min_outro_y = h.saturating_sub(2400).max(intro_floor);
    let mut bot_candidates: Vec<&OcrRegion> = card_regions
        .iter()
        .copied()
        .filter(|r| {
            let y = r.bbox.y as u32;
            y >= min_outro_y && !r.text.to_ascii_lowercase().contains("ecomix")
        })
        .collect();
    bot_candidates.sort_by_key(|r| std::cmp::Reverse(r.bbox.bottom()));
    if let Some(last_bot) = bot_candidates.first() {
        let chain_bottom = last_bot.bbox.bottom() as u32;
        if chain_bottom > h.saturating_sub(900) {
            let mut chain_top = last_bot.bbox.y as u32;
            let mut chain_count = 1usize;
            for r in bot_candidates.iter().skip(1) {
                let rb = r.bbox.bottom() as u32;
                let blocked = chain_top > rb + 12
                    && has_intervening_comic_content(img, ocr, rb + 4, chain_top);
                if !blocked
                    && rb.saturating_add(750) >= chain_top
                    && (r.bbox.y as u32) >= min_outro_y
                {
                    chain_top = chain_top.min(r.bbox.y as u32);
                    chain_count += 1;
                } else {
                    break;
                }
            }
            if chain_count >= 2
                && chain_bottom.saturating_sub(chain_top) >= 90
                && !has_intervening_comic_content(img, ocr, chain_bottom, h)
            {
                let search_start = chain_top.saturating_sub(420).max(intro_floor);
                if let Some(mut gutter_y) = find_uniform_gutter_up(img, search_start, chain_top, 10)
                {
                    // Trim back past any leading dark top padding of the outro card into clean gutter
                    let dark_floor = gutter_y.saturating_sub(260).max(intro_floor);
                    while gutter_y > dark_floor && is_dark_uniform_row(img, gutter_y) {
                        gutter_y = gutter_y.saturating_sub(1);
                    }
                    bands.outro_top_y = Some(gutter_y);
                    // Also check for raw publisher watermark (`ecomix.com` + Hangul logo) sitting
                    // in the white gutter within 420px above `gutter_y`.
                    for r in &credit_regions {
                        if r.text.to_ascii_lowercase().contains("ecomix") {
                            let ry = r.bbox.y as u32;
                            if ry < gutter_y && gutter_y.saturating_sub(ry) <= 420 {
                                let wipe_top = ry.saturating_sub(130).max(intro_floor);
                                if let Some(clean_y) =
                                    find_uniform_gutter_up(img, wipe_top.saturating_sub(80), wipe_top, 6)
                                {
                                    bands.pre_outro_wipe = Some((clean_y, gutter_y));
                                } else {
                                    bands.pre_outro_wipe = Some((wipe_top, gutter_y));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. MID-CHAPTER FULL-WIDTH QR / LINK PROMO CARDS (e.g. `FIND US! / SCAN ME! / DIVATOON.COM`)
    // Strictly between `intro_floor` and `outro_ceil`, bounded above & below by >=12 uniform
    // gutter rows with >=2 confirmed credit anchors and ZERO comic dialogue inside the band.
    let outro_ceil = bands
        .pre_outro_wipe
        .map(|(w1, _)| w1)
        .unwrap_or_else(|| bands.outro_top_y.unwrap_or(h))
        .min(h);
    bands.mid_promo_banners =
        detect_midpage_promo_banners(img, ocr, &card_regions, intro_floor, outro_ceil);

    bands
}

fn detect_midpage_promo_banners(
    img: &RgbImage,
    ocr: &OcrResult,
    card_regions: &[&OcrRegion],
    intro_floor: u32,
    outro_ceil: u32,
) -> Vec<(u32, u32)> {
    let h = img.height();
    if outro_ceil <= intro_floor + 400 {
        return Vec::new();
    }
    let mut mid_cands: Vec<&OcrRegion> = card_regions
        .iter()
        .copied()
        .filter(|r| {
            let y = r.bbox.y.max(0) as u32;
            let b = r.bbox.bottom().max(0) as u32;
            y >= intro_floor && b <= outro_ceil
        })
        .collect();
    if mid_cands.len() < 2 {
        return Vec::new();
    }
    mid_cands.sort_by_key(|r| r.bbox.y);

    // Group vertically adjacent credit anchors into clusters (<= 260px apart, no intervening dialogue/panel)
    let mut clusters: Vec<(u32, u32, usize)> = Vec::new();
    for r in mid_cands {
        let ry = r.bbox.y.max(0) as u32;
        let rb = r.bbox.bottom().max(0) as u32;
        if let Some((c_top, c_bot, cnt)) = clusters.last_mut() {
            let blocked = ry > *c_bot + 12 && has_intervening_comic_content(img, ocr, *c_bot + 4, ry);
            if !blocked && ry <= c_bot.saturating_add(260) {
                *c_top = (*c_top).min(ry);
                *c_bot = (*c_bot).max(rb);
                *cnt += 1;
                continue;
            }
        }
        clusters.push((ry, rb, 1));
    }

    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut total_removed = 0u32;
    for (c_top, c_bot, cnt) in clusters {
        if cnt < 2 {
            continue;
        }
        let search_up = c_top.saturating_sub(260).max(intro_floor);
        let search_dn = (c_bot + 260).min(outro_ceil);
        let Some(mut b_top) = find_uniform_gutter_up(img, search_up, c_top, 12) else {
            continue;
        };
        let Some(mut b_bot) = find_uniform_gutter_down(img, c_bot.saturating_add(4), search_dn, 12)
        else {
            continue;
        };
        // Trim past any dark uniform padding that is part of the promo card itself
        let dark_up_floor = b_top.saturating_sub(200).max(intro_floor);
        while b_top > dark_up_floor && is_dark_uniform_row(img, b_top.saturating_sub(1)) {
            b_top = b_top.saturating_sub(1);
        }
        let dark_dn_limit = (b_bot + 200).min(outro_ceil);
        while b_bot < dark_dn_limit && is_dark_uniform_row(img, b_bot) {
            b_bot += 1;
        }

        let banner_h = b_bot.saturating_sub(b_top);
        if !(120..=900).contains(&banner_h) {
            continue;
        }
        if h.saturating_sub(total_removed.saturating_add(banner_h)) < 400 {
            continue;
        }
        // Verify ZERO real non-promo comic dialogue inside `[b_top, b_bot)`
        let has_real_dialogue = ocr.regions.iter().any(|r| {
            let ry = r.bbox.y.max(0) as u32;
            let rb = r.bbox.bottom().max(0) as u32;
            let overlaps = rb > b_top && ry < b_bot;
            if !overlaps || r.confidence < 0.70 || confirmed_credit(&r.text) {
                return false;
            }
            r.text.chars().filter(|c| c.is_alphanumeric()).count() >= 4
        });
        if has_real_dialogue {
            continue;
        }

        if let Some(last) = out.last_mut() {
            if b_top <= last.1 {
                let extra = b_bot.saturating_sub(last.1);
                last.1 = last.1.max(b_bot);
                total_removed = total_removed.saturating_add(extra);
                continue;
            }
        }
        total_removed = total_removed.saturating_add(banner_h);
        out.push((b_top, b_bot));
    }
    out
}

/// Crop `[crop_start, crop_end)` vertically and physically splice out every `[b1, b2)` band in
/// `spliced_bands` (in original image coordinates), returning the cleanly joined image.
pub fn crop_and_splice_image(
    img: &RgbImage,
    crop_start: u32,
    crop_end: u32,
    spliced_bands: &[(u32, u32)],
) -> RgbImage {
    let (w, h) = img.dimensions();
    let start = crop_start.min(h);
    let end = crop_end.min(h).max(start);
    let mut bands: Vec<(u32, u32)> = spliced_bands
        .iter()
        .filter_map(|&(b1, b2)| {
            let c1 = b1.clamp(start, end);
            let c2 = b2.clamp(start, end);
            (c2 > c1).then_some((c1, c2))
        })
        .collect();
    bands.sort_by_key(|&(b1, _)| b1);
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (b1, b2) in bands {
        if let Some(last) = merged.last_mut() {
            if b1 <= last.1 {
                last.1 = last.1.max(b2);
                continue;
            }
        }
        merged.push((b1, b2));
    }
    let removed: u32 = merged.iter().map(|(b1, b2)| b2 - b1).sum();
    let new_h = (end - start).saturating_sub(removed);
    if new_h == 0 || (start == 0 && end == h && merged.is_empty()) {
        return img.clone();
    }
    let mut out = RgbImage::new(w, new_h);
    let mut dst_y = 0u32;
    let mut cursor = start;
    for (b1, b2) in merged {
        if b1 > cursor {
            let seg_h = b1 - cursor;
            let seg = imageops::crop_imm(img, 0, cursor, w, seg_h).to_image();
            imageops::replace(&mut out, &seg, 0, dst_y as i64);
            dst_y += seg_h;
        }
        cursor = b2;
    }
    if end > cursor {
        let seg_h = end - cursor;
        let seg = imageops::crop_imm(img, 0, cursor, w, seg_h).to_image();
        imageops::replace(&mut out, &seg, 0, dst_y as i64);
    }
    out
}

/// Map an original Y coordinate into the cropped-and-spliced image coordinate space.
/// Returns `None` if `y` falls outside `[crop_start, crop_end)` or inside a spliced-out band.
pub fn map_y_after_crop_and_splice(
    y: i32,
    crop_start: u32,
    crop_end: u32,
    spliced_bands: &[(u32, u32)],
) -> Option<i32> {
    if y < crop_start as i32 || y >= crop_end as i32 {
        return None;
    }
    let yu = y as u32;
    let mut removed_above = 0u32;
    for &(b1, b2) in spliced_bands {
        let c1 = b1.clamp(crop_start, crop_end);
        let c2 = b2.clamp(crop_start, crop_end);
        if c2 <= c1 {
            continue;
        }
        if yu >= c1 && yu < c2 {
            return None;
        }
        if c2 <= yu {
            removed_above = removed_above.saturating_add(c2 - c1);
        }
    }
    Some((yu - crop_start - removed_above) as i32)
}

#[derive(Debug, Clone, Default)]
pub struct BrandingReplaceReport {
    pub intro_replaced: bool,
    pub outro_replaced: bool,
    /// True when a standalone outro credit card was painted in-place with Ryukomik's banner
    /// (so we should not append a second outro banner underneath).
    pub outro_painted_in_place: bool,
    /// Pixels cleanly cropped from the top of the image to remove a raw intro credit card.
    pub crop_top: u32,
    /// Pixels cleanly cropped from the bottom of the image to remove a raw outro credit card.
    pub crop_bottom: u32,
    /// Mid-chapter full-width promo/QR banner bands `[y1, y2)` (original image coords) physically
    /// spliced out of the strip.
    pub spliced_bands: Vec<(u32, u32)>,
    /// Total vertical pixels removed by `spliced_bands`.
    pub spliced_removed_height: u32,
    /// Height in pixels of the Ryukomik outro banner cleanly appended to the final strip.
    pub banner_appended_height: u32,
    pub pills_replaced: usize,
    pub visual_logos_replaced: usize,
    /// True when the page had no raw scanlator pills/logos, so Ryukomik's logo was stamped
    /// cleanly in an empty gutter band (or clean corner fallback).
    pub fallback_logo_stamped: bool,
}

/// Optional callback invoked to inpaint the artwork portion of a mid-page scanlator pill.
/// Receives `(image, target_art_rect, context_bounds)` and returns `true` if handled.
pub type PillInpaintFn<'a> = &'a mut dyn FnMut(&mut RgbImage, BBox, BBox) -> bool;

fn cached_templates_for_dir(branding_dir: &Path) -> Vec<crate::template::VisualLogoTemplate> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<crate::template::VisualLogoTemplate>>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = branding_dir.to_path_buf();
    if let Ok(guard) = cache.lock() {
        if let Some(found) = guard.get(&key) {
            return found.clone();
        }
    }
    let loaded = crate::template::load_logo_templates(branding_dir);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, loaded.clone());
    }
    loaded
}

/// Detect and remove/replace ALL raw scanlator credits/logos on `img`:
/// 1. Full-width top intro warning/promo card -> cleanly CROPPED OFF (never patched line-by-line).
/// 2. Full-width bottom outro credit card (+ publisher credit above it) -> cleanly CROPPED OFF.
/// 3. Mid-page scanlator badge/ribbon pills (e.g. ThunderScans purple hexagon + ribbon,
///    NYXSCANS, RINKOCOMICS, Divascans, MistScans/LuaComic/Luster/KenComics pills) -> erased cleanly via
///    MI-GAN/LaMa and stamped with Ryukomik.com.
/// 4. Mid-chapter full-width QR/link promo cards -> physically SPLICED OUT cleanly.
/// 5. Textless visual logo emblems (`vortex-red-template.png` & `templates/*.png`) -> detected via
///    multi-scale ZNCC visual template matching and seamlessly reconstructed via MI-GAN/LaMa ONNX.
pub fn replace_scanlator_branding(
    img: &mut RgbImage,
    ocr: &OcrResult,
    logo_path: &Path,
    banner_path: &Path,
) -> BrandingReplaceReport {
    replace_scanlator_branding_with_inpaint(img, ocr, logo_path, banner_path, None)
}

/// Same as `replace_scanlator_branding`, optionally using an external inpaint callback (MI-GAN/LaMa ONNX)
/// to seamlessly reconstruct panel artwork underneath mid-page scanlator pills and textless visual logos.
pub fn replace_scanlator_branding_with_inpaint(
    img: &mut RgbImage,
    ocr: &OcrResult,
    logo_path: &Path,
    banner_path: &Path,
    mut inpaint_fn: Option<PillInpaintFn<'_>>,
) -> BrandingReplaceReport {
    let mut report = BrandingReplaceReport::default();
    let (w, h) = img.dimensions();
    if w < 100 || h < 100 {
        return report;
    }

    let credit_regions: Vec<&OcrRegion> = ocr
        .regions
        .iter()
        .filter(|r| confirmed_credit(&r.text))
        .collect();

    let mut intro_bottom_y = 0u32;
    let mut outro_top_y = h;
    let mut crop_start = 0u32;
    let mut crop_end = h;
    let mut spliced_bands: Vec<(u32, u32)> = Vec::new();
    let mut replaced_boxes: Vec<BBox> = Vec::new();
    let prepared_logo = load_trimmed_outlined_logo(logo_path);

    if !credit_regions.is_empty() {
        let bands = detect_credit_card_bands(img, ocr);
        intro_bottom_y = bands.intro_bottom_y.unwrap_or(0);
        outro_top_y = bands.outro_top_y.unwrap_or(h);

        // Compute clean top/bottom crop bounds to cut raw intro & outro credit cards completely.
        // Include `pre_outro_wipe` (e.g. `ecomix.com`) inside the bottom crop when present.
        let desired_start = bands.intro_bottom_y.unwrap_or(0).min(h);
        let desired_end = match (bands.outro_top_y, bands.pre_outro_wipe) {
            (Some(oy), Some((w1, _))) => w1.min(oy),
            (Some(oy), None) => oy,
            _ => h,
        }
        .min(h);

        if desired_end.saturating_sub(desired_start) >= 240 {
            crop_start = desired_start;
            crop_end = desired_end;
            if crop_start > 0 {
                report.intro_replaced = true;
            }
            if crop_end < h {
                report.outro_replaced = true;
            }
        } else {
            // Standalone full-page credit card: paint single clean Ryukomik banner instead of 0px crop.
            if let Some(y_end) = bands.intro_bottom_y {
                paint_ryukomik_banner_region(img, 0, y_end, banner_path);
                report.intro_replaced = true;
            }
            if let Some(y_start) = bands.outro_top_y {
                paint_ryukomik_banner_region(img, y_start, h, banner_path);
                report.outro_replaced = true;
                report.outro_painted_in_place = true;
            }
        }

        spliced_bands = bands
            .mid_promo_banners
            .iter()
            .copied()
            .filter(|&(b1, b2)| b1 >= crop_start && b2 <= crop_end && b2 > b1 + 16)
            .collect();

        // 3. MID-PAGE SCANLATOR BADGES / RIBBON PILLS / FLOATING WATERMARKS
        let mut mid_items: Vec<(BBox, String)> = credit_regions
            .iter()
            .filter(|r| {
                let y = r.bbox.y as u32;
                let b = r.bbox.bottom() as u32;
                let in_pre_wipe = bands
                    .pre_outro_wipe
                    .is_some_and(|(w1, w2)| y >= w1 && b <= w2);
                let in_mid_splice = spliced_bands.iter().any(|&(b1, b2)| b > b1 && y < b2);
                y >= intro_bottom_y && b <= outro_top_y && !in_pre_wipe && !in_mid_splice
            })
            .map(|r| (r.bbox, r.text.trim().to_string()))
            .collect();
        mid_items.sort_by_key(|(b, _)| (b.y, b.x));

        let mut merged_pills: Vec<(BBox, String)> = Vec::new();
        for (b, txt) in mid_items {
            if let Some((last_box, last_txt)) = merged_pills.last_mut() {
                let y_gap = b.y - last_box.bottom();
                let x_near = (b.x - last_box.right()).max(last_box.x - b.right()) < 160;
                if y_gap <= 50 && x_near {
                    *last_box = last_box.union(&b);
                    if !txt.is_empty() {
                        last_txt.push(' ');
                        last_txt.push_str(&txt);
                    }
                    continue;
                }
            }
            merged_pills.push((b, txt));
        }

        // Anti-stacking guard: always erase raw pills, but never stamp a Ryukomik logo within
        // 600px vertically of another already-stamped logo.
        let mut last_stamped_y: Option<i32> = None;
        for (pill_text_box, cluster_text) in merged_pills {
            if pill_text_box.width < 20 || pill_text_box.height < 8 {
                continue;
            }
            let allow_stamp = last_stamped_y
                .is_none_or(|prev_y| (pill_text_box.y - prev_y).abs() >= 600);
            let logo_for_pill = if allow_stamp {
                prepared_logo.as_ref()
            } else {
                None
            };
            if replace_midpage_credit_item(
                img,
                pill_text_box,
                &cluster_text,
                logo_for_pill,
                &mut inpaint_fn,
            ) {
                report.pills_replaced += 1;
                if logo_for_pill.is_some() {
                    last_stamped_y = Some(pill_text_box.y);
                }
                replaced_boxes.push(pill_text_box.expand(96, 48, w, h));
            }
        }
    }

    // 4. TEXTLESS VISUAL TEMPLATE MATCHING (e.g. Vortex red emblem & custom templates/*.png)
    if let Some(branding_dir) = banner_path.parent().or_else(|| logo_path.parent()) {
        if branding_dir.is_dir() {
            let templates = cached_templates_for_dir(branding_dir);
            if !templates.is_empty() {
                let visual_hits = crate::template::detect_visual_logos(
                    img,
                    &templates,
                    intro_bottom_y.max(crop_start),
                    outro_top_y.min(crop_end),
                );
                for hit in visual_hits {
                    let in_mid_splice = spliced_bands
                        .iter()
                        .any(|&(b1, b2)| hit.bbox.bottom() as u32 > b1 && (hit.bbox.y.max(0) as u32) < b2);
                    if in_mid_splice {
                        continue;
                    }
                    let already_handled = replaced_boxes.iter().any(|rb| {
                        let ix1 = rb.x.max(hit.bbox.x);
                        let iy1 = rb.y.max(hit.bbox.y);
                        let ix2 = rb.right().min(hit.bbox.right());
                        let iy2 = rb.bottom().min(hit.bbox.bottom());
                        ix2 > ix1 && iy2 > iy1
                    });
                    if already_handled {
                        continue;
                    }
                    let pad = hit.bbox.expand(8, 8, w, h);
                    let stamp_over = if hit.kind == crate::template::TemplateMatchKind::ColorPatch
                        && hit.bbox.width >= 130
                    {
                        prepared_logo.as_ref()
                    } else {
                        None
                    };
                    if erase_visual_logo_rect(img, pad, stamp_over, &mut inpaint_fn) {
                        report.visual_logos_replaced += 1;
                        replaced_boxes.push(pad);
                    }
                }
            }
        }
    }

    // 5. Physically crop raw intro/outro credit bands and splice out mid-chapter promo/QR cards
    let splice_removed: u32 = spliced_bands.iter().map(|(b1, b2)| b2.saturating_sub(*b1)).sum();
    if (crop_start > 0 || crop_end < h || splice_removed > 0)
        && crop_end.saturating_sub(crop_start) > splice_removed + 16
    {
        *img = crop_and_splice_image(img, crop_start, crop_end, &spliced_bands);
        report.crop_top = crop_start;
        report.crop_bottom = h - crop_end;
        report.spliced_removed_height = splice_removed;
        report.spliced_bands = spliced_bands;
    }

    report
}

/// Legacy wrapper kept for backwards compatibility.
pub fn erase_scanlator_pills(img: &mut RgbImage, ocr: &OcrResult) -> usize {
    let rep = replace_scanlator_branding(
        img,
        ocr,
        Path::new("assets/branding/watermark.png"),
        Path::new("assets/branding/banner.png"),
    );
    rep.pills_replaced + usize::from(rep.intro_replaced) + usize::from(rep.outro_replaced)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MidpageCreditKind {
    /// Floating 2-line / translucent decorative watermark (e.g. `RINKO` + `COMICS.COM`, `OMICS.COM`, `MIeS.COM`)
    FloatingWatermark,
    /// Compact 1-line opaque badge pill with small left emblem (e.g. orange `RINKOCOMICS.COM` pill)
    CompactPill,
    /// Wide opaque ribbon/hexagon badge pill (e.g. ThunderScans purple hexagon + 2-line ribbon)
    WidePill,
}

fn classify_midpage_credit(text_box: BBox, cluster_text: &str) -> MidpageCreditKind {
    let lc = cluster_text.trim().to_ascii_lowercase();
    let compact_no_ws: String = lc.chars().filter(|c| !c.is_whitespace()).collect();
    let is_wide_phrase = lc.contains("read")
        || lc.contains("thunder")
        || lc.contains("luacomic")
        || lc.contains("mistscans")
        || lc.contains("mist scans")
        || lc.contains("asura")
        || lc.contains("vortex")
        || lc.contains("reaper")
        || lc.contains("flame")
        || lc.contains("luster")
        || lc.contains("ken");
    if is_wide_phrase {
        return MidpageCreditKind::WidePill;
    }
    // Single-line compact domain pill like `NYXSCANS.COM`, `RINKOCOMICS.COM`, `RINROCOMICS.COM`, `RINKDCOMICS.COM`
    let is_rinko_domain_pill = (compact_no_ws.contains("rinkocomics")
        || compact_no_ws.contains("rinrocomics")
        || compact_no_ws.contains("rinkdcomics")
        || (compact_no_ws.starts_with("rin") && compact_no_ws.contains("comics.com")))
        && text_box.height <= 34;
    let is_nyx_pill = compact_no_ws.contains("nyxscans") || compact_no_ws.contains("nyxscan");
    let is_lunatoons_pill =
        compact_no_ws.contains("lunatoons") || compact_no_ws.contains("lunatoon");
    let is_divascans_pill = compact_no_ws.contains("divascans")
        || compact_no_ws.contains("divascan")
        || compact_no_ws.contains("divatoon");
    if is_rinko_domain_pill || is_nyx_pill || is_lunatoons_pill || is_divascans_pill {
        return MidpageCreditKind::CompactPill;
    }
    // Stacked decorative watermark (`RINKO COMICS.COM`, `RINKO COMCS.COM`, `RIN KO CONHICS.COM`)
    // or partial fragment (`COMICS.COM`, `OMICS.COM`, `MIeS.COM`, `CS.COM`, `RINKO`)
    let is_floating = lc.contains("rinko")
        || lc.contains("rinkc")
        || lc.contains("rinkd")
        || lc.contains("rinro")
        || lc.contains("rin ko")
        || lc.contains("inko")
        || lc == "rink"
        || compact_no_ws.contains("conhics.com")
        || compact_no_ws.contains("comcs.com")
        || compact_no_ws == "comics.com"
        || compact_no_ws == "omics.com"
        || compact_no_ws == "cs.com"
        || compact_no_ws == "ics.com"
        || compact_no_ws == "mies.com";
    if is_floating {
        return MidpageCreditKind::FloatingWatermark;
    }
    if text_box.height <= 34 && !lc.contains(' ') {
        MidpageCreditKind::CompactPill
    } else {
        MidpageCreditKind::WidePill
    }
}

/// Sample a 4px ring strictly outside `[x1..x2, y1..y2)` and return `(median_rgb, max_channel_std)`.
fn sample_ring_uniformity(
    img: &RgbImage,
    x1: u32,
    y1: u32,
    x2: u32,
    y2: u32,
) -> Option<([u8; 3], f32)> {
    let (w, h) = img.dimensions();
    let rx1 = x1.saturating_sub(4);
    let ry1 = y1.saturating_sub(4);
    let rx2 = (x2 + 4).min(w);
    let ry2 = (y2 + 4).min(h);
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for y in ry1..ry2 {
        for x in rx1..rx2 {
            if x >= x1 && x < x2 && y >= y1 && y < y2 {
                continue;
            }
            let p = img.get_pixel(x, y);
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    if rs.len() < 16 {
        return None;
    }
    let ch_std = |vals: &[u8]| -> f32 {
        let mean = vals.iter().map(|&v| v as f32).sum::<f32>() / vals.len() as f32;
        let var = vals
            .iter()
            .map(|&v| {
                let d = v as f32 - mean;
                d * d
            })
            .sum::<f32>()
            / vals.len() as f32;
        var.sqrt()
    };
    let max_std = ch_std(&rs).max(ch_std(&gs)).max(ch_std(&bs));
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    Some(([rs[mid], gs[mid], bs[mid]], max_std))
}

fn fill_row_outside_average(img: &mut RgbImage, ty: u32, span_x1: u32, span_x2: u32, fallback: [u8; 3]) {
    let w = img.width();
    let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
    for x in (0..w).step_by(4) {
        if x >= span_x1 && x < span_x2 {
            continue;
        }
        let p = img.get_pixel(x, ty);
        sr += p[0] as u64;
        sg += p[1] as u64;
        sb += p[2] as u64;
        n += 1;
    }
    let fill = if n > 0 {
        Rgb([(sr / n) as u8, (sg / n) as u8, (sb / n) as u8])
    } else {
        Rgb(fallback)
    };
    for x in span_x1..span_x2 {
        img.put_pixel(x, ty, fill);
    }
}

/// Handle a mid-page scanlator credit item:
/// - Floating translucent watermarks (`RINKO COMICS.COM`): cleanly flat-erase ONLY when sitting on a
///   uniform gutter/background (`std <= 18.0`); leave untouched if overlapping hair/face/bubble borders.
/// - Panel-edge badge pills (`LUNATOONS.ORG`, `NYXSCANS.COM`, `RINKOCOMICS.COM`, `EN-THUNDERSCANS.COM`, etc.):
///   detect top/bottom AND left/right side-margin gutters + crisp dark panel borders, and inpaint the
///   panel art side cleanly without bleeding artwork into white gutters.
fn replace_midpage_credit_item(
    img: &mut RgbImage,
    text_box: BBox,
    cluster_text: &str,
    logo: Option<&RgbaImage>,
    inpaint_fn: &mut Option<PillInpaintFn<'_>>,
) -> bool {
    let (w, h) = img.dimensions();
    let kind = classify_midpage_credit(text_box, cluster_text);

    if kind == MidpageCreditKind::FloatingWatermark {
        let lc = cluster_text.trim().to_ascii_lowercase();
        let is_bottom_line_only = text_box.height <= 26
            && (lc.contains("omics.com")
                || lc.contains("comics.com")
                || lc.contains("conhics.com")
                || lc.contains("comcs.com")
                || lc.contains("cs.com")
                || lc.contains("mies.com"))
            && !lc.contains("rink")
            && !lc.contains("rin ");
        let wm_x1 = (text_box.x - if is_bottom_line_only { 38 } else { 18 }).max(0) as u32;
        let wm_x2 = (text_box.right() + 18).min(w as i32) as u32;
        let wm_y1 = (text_box.y - if is_bottom_line_only { 48 } else { 14 }).max(0) as u32;
        let wm_y2 = (text_box.bottom() + 14).min(h as i32) as u32;
        if wm_x2 <= wm_x1 + 10 || wm_y2 <= wm_y1 + 10 {
            return false;
        }
        // Only erase floating watermarks sitting cleanly on uniform gutters/backgrounds.
        // Leave watermarks overlapping hair/faces/spiky bubbles untouched to avoid damaging art.
        if let Some((fill_rgb, max_std)) = sample_ring_uniformity(img, wm_x1, wm_y1, wm_x2, wm_y2) {
            if max_std <= 18.0 {
                for y in wm_y1..wm_y2 {
                    for x in wm_x1..wm_x2 {
                        img.put_pixel(x, y, Rgb(fill_rgb));
                    }
                }
                return true;
            }
        }
        return false;
    }

    let lc_cluster = cluster_text.trim().to_ascii_lowercase();
    let is_lunatoons = lc_cluster.contains("lunatoon");
    let is_divascans = lc_cluster.contains("diva");
    let (pad_l, pad_r, pad_t, pad_b) = match kind {
        MidpageCreditKind::CompactPill if is_divascans => (18, 18, 22, 14),
        MidpageCreditKind::CompactPill if is_lunatoons => (76, 28, 24, 24),
        MidpageCreditKind::CompactPill => (104, 44, 38, 34),
        MidpageCreditKind::WidePill => (128, 64, 42, 42),
        MidpageCreditKind::FloatingWatermark => unreachable!(),
    };
    let pill_x1 = (text_box.x - pad_l).max(0) as u32;
    let pill_x2 = (text_box.right() + pad_r).min(w as i32) as u32;
    let pill_y1 = (text_box.y - pad_t).max(0) as u32;
    let pill_y2 = (text_box.bottom() + pad_b).min(h as i32) as u32;
    if pill_x2 <= pill_x1 + 10 || pill_y2 <= pill_y1 + 10 {
        return false;
    }

    let mid_y = (text_box.center_y() as u32).clamp(pill_y1, pill_y2);

    // Detect clean horizontal gutter (pure white or black) at the BOTTOM of the pill
    // (badges straddling a panel's bottom border, e.g. ThunderScans).
    let mut bottom_gutter_start_y = pill_y2;
    let mut bottom_gutter_rgb = [255u8, 255, 255];
    {
        let mut run_len = 0u32;
        let mut run_start = pill_y2;
        let mut run_color: Option<[u8; 3]> = None;
        let scan_end = (pill_y2 + 18).min(h);
        for y in mid_y..scan_end {
            if let Some(bg) = row_gutter_color_outside_span(img, y, pill_x1, pill_x2) {
                if run_color == Some(bg) {
                    run_len += 1;
                } else {
                    run_color = Some(bg);
                    run_start = y;
                    run_len = 1;
                }
                if run_len >= 6 {
                    bottom_gutter_start_y = run_start.min(pill_y2);
                    bottom_gutter_rgb = bg;
                    break;
                }
            } else {
                run_len = 0;
                run_color = None;
            }
        }
    }

    // Detect clean horizontal gutter (pure white or black) at the TOP of the pill
    // (badges straddling a panel's top border, e.g. orange RINKOCOMICS.COM or LUNATOONS.ORG pill).
    let mut top_gutter_end_y = pill_y1;
    let mut top_gutter_rgb = [255u8, 255, 255];
    {
        let mut run_len = 0u32;
        let mut run_bottom = pill_y1;
        let mut run_color: Option<[u8; 3]> = None;
        let scan_start = pill_y1.saturating_sub(18);
        for y in (scan_start..=mid_y.min(h.saturating_sub(1))).rev() {
            if let Some(bg) = row_gutter_color_outside_span(img, y, pill_x1, pill_x2) {
                if run_color == Some(bg) {
                    run_len += 1;
                } else {
                    run_color = Some(bg);
                    run_bottom = y + 1;
                    run_len = 1;
                }
                if run_len >= 6 {
                    top_gutter_end_y = run_bottom.max(pill_y1).min(pill_y2);
                    top_gutter_rgb = bg;
                    break;
                }
            } else {
                run_len = 0;
                run_color = None;
            }
        }
    }

    let has_bottom_gutter = bottom_gutter_start_y < pill_y2;
    let has_top_gutter = top_gutter_end_y > pill_y1;

    // Detect clean vertical side margins (left/right white gutters outside the panel frame)
    // by inspecting a 20px reference band on the panel side immediately above or below the pill.
    let mut art_left_x = pill_x1;
    let mut art_right_x = pill_x2;
    let mut side_gutter_rgb = [255u8, 255, 255];
    let mut left_border_span: Option<(u32, u32, [u8; 3])> = None;
    let mut right_border_span: Option<(u32, u32, [u8; 3])> = None;
    {
        let ref_band = if has_top_gutter && !has_bottom_gutter && pill_y2 + 24 <= h {
            side_gutter_rgb = top_gutter_rgb;
            Some((pill_y2 + 4, (pill_y2 + 24).min(h)))
        } else if has_bottom_gutter && !has_top_gutter && pill_y1 >= 24 {
            side_gutter_rgb = bottom_gutter_rgb;
            Some((pill_y1.saturating_sub(24), pill_y1.saturating_sub(4)))
        } else if !has_top_gutter && !has_bottom_gutter && pill_y1 >= 24 {
            // Pill sits inside a panel corner near the left or right white side margin
            Some((pill_y1.saturating_sub(24), pill_y1.saturating_sub(4)))
        } else {
            None
        };
        if let Some((ry1, ry2)) = ref_band {
            if ry2 > ry1 + 6 {
                let col_matches_gutter = |x: u32, target: [u8; 3]| -> bool {
                    let mut ok = 0u32;
                    let total = ry2 - ry1;
                    for y in ry1..ry2 {
                        let p = img.get_pixel(x, y);
                        if (p[0] as i32 - target[0] as i32).abs() <= 14
                            && (p[1] as i32 - target[1] as i32).abs() <= 14
                            && (p[2] as i32 - target[2] as i32).abs() <= 14
                        {
                            ok += 1;
                        }
                    }
                    ok * 100 >= total * 88
                };
                let col_is_dark_border = |x: u32| -> Option<[u8; 3]> {
                    let (mut sr, mut sg, mut sb, mut dark) = (0u64, 0u64, 0u64, 0u64);
                    let total = (ry2 - ry1) as u64;
                    for y in ry1..ry2 {
                        let p = img.get_pixel(x, y);
                        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                        if luma <= 72.0 {
                            sr += p[0] as u64;
                            sg += p[1] as u64;
                            sb += p[2] as u64;
                            dark += 1;
                        }
                    }
                    if dark * 100 >= total * 85 {
                        Some([(sr / dark) as u8, (sg / dark) as u8, (sb / dark) as u8])
                    } else {
                        None
                    }
                };
                // Left side margin scan
                if pill_x1 <= 40 && col_matches_gutter(pill_x1, side_gutter_rgb) {
                    let mut lx = pill_x1;
                    let limit = (pill_x1 + 80).min(pill_x2.saturating_sub(24));
                    while lx < limit && col_matches_gutter(lx, side_gutter_rgb) {
                        lx += 1;
                    }
                    if lx > pill_x1 + 2 {
                        art_left_x = lx;
                        // Detect vertical dark panel border directly to the right of the white margin
                        let b_start = lx;
                        let mut b_end = lx;
                        let mut b_rgb = [15u8, 15, 15];
                        while b_end < (b_start + 6).min(pill_x2) {
                            if let Some(rgb) = col_is_dark_border(b_end) {
                                b_rgb = rgb;
                                b_end += 1;
                            } else {
                                break;
                            }
                        }
                        if b_end > b_start {
                            left_border_span = Some((b_start, b_end, b_rgb));
                            art_left_x = b_end;
                        }
                    }
                }
                // Right side margin scan
                if pill_x2 + 40 >= w && col_matches_gutter(pill_x2 - 1, side_gutter_rgb) {
                    let mut rx = pill_x2;
                    let limit = pill_x2.saturating_sub(80).max(art_left_x + 24);
                    while rx > limit && col_matches_gutter(rx - 1, side_gutter_rgb) {
                        rx -= 1;
                    }
                    if rx + 2 < pill_x2 {
                        art_right_x = rx;
                        let b_end = rx;
                        let mut b_start = rx;
                        let mut b_rgb = [15u8, 15, 15];
                        while b_start > b_end.saturating_sub(6).max(art_left_x) {
                            if let Some(rgb) = col_is_dark_border(b_start - 1) {
                                b_rgb = rgb;
                                b_start -= 1;
                            } else {
                                break;
                            }
                        }
                        if b_end > b_start {
                            right_border_span = Some((b_start, b_end, b_rgb));
                            art_right_x = b_start;
                        }
                    }
                }
            }
        }
    }

    // 1. Fill bottom gutter & restore dark panel border directly ABOVE it
    let mut art_bottom_y = bottom_gutter_start_y;
    let border_x1 = left_border_span.map(|(s, _, _)| s).unwrap_or(art_left_x);
    let border_x2 = right_border_span.map(|(_, e, _)| e).unwrap_or(art_right_x);
    if has_bottom_gutter {
        for y in bottom_gutter_start_y..pill_y2 {
            for x in pill_x1..pill_x2 {
                img.put_pixel(x, y, Rgb(bottom_gutter_rgb));
            }
        }
        let border_scan_start = bottom_gutter_start_y.saturating_sub(7).max(pill_y1);
        let mut found_border = false;
        let mut lowest_border_y = bottom_gutter_start_y;
        for y in (border_scan_start..bottom_gutter_start_y).rev() {
            if let Some(border_rgb) = row_dark_border_outside_span(img, y, pill_x1, pill_x2) {
                for x in border_x1..border_x2 {
                    img.put_pixel(x, y, Rgb(border_rgb));
                }
                if !found_border {
                    lowest_border_y = y;
                    found_border = true;
                }
                art_bottom_y = y;
            } else if found_border || bottom_gutter_start_y - y >= 3 {
                break;
            }
        }
        if found_border && lowest_border_y + 1 < bottom_gutter_start_y {
            for ty in (lowest_border_y + 1)..bottom_gutter_start_y {
                fill_row_outside_average(img, ty, border_x1, border_x2, bottom_gutter_rgb);
            }
        }
    }

    // 2. Fill top gutter & restore dark panel border directly BELOW it
    let mut art_top_y = top_gutter_end_y;
    if has_top_gutter {
        for y in pill_y1..top_gutter_end_y {
            for x in pill_x1..pill_x2 {
                img.put_pixel(x, y, Rgb(top_gutter_rgb));
            }
        }
        let border_scan_end = (top_gutter_end_y + 7).min(art_bottom_y);
        let mut found_border = false;
        let mut highest_border_y = top_gutter_end_y;
        for y in top_gutter_end_y..border_scan_end {
            if let Some(border_rgb) = row_dark_border_outside_span(img, y, pill_x1, pill_x2) {
                for x in border_x1..border_x2 {
                    img.put_pixel(x, y, Rgb(border_rgb));
                }
                if !found_border {
                    highest_border_y = y;
                    found_border = true;
                }
                art_top_y = y + 1;
            } else if found_border || y - top_gutter_end_y >= 2 {
                break;
            }
        }
        if found_border && highest_border_y > top_gutter_end_y {
            for ty in top_gutter_end_y..highest_border_y {
                fill_row_outside_average(img, ty, border_x1, border_x2, top_gutter_rgb);
            }
        }
    }

    // 2b. Fill clean left/right vertical side margins and restore crisp vertical panel borders
    let left_margin_end = left_border_span.map(|(s, _, _)| s).unwrap_or(art_left_x);
    if left_margin_end > pill_x1 {
        for y in pill_y1..pill_y2 {
            for x in pill_x1..left_margin_end {
                img.put_pixel(x, y, Rgb(side_gutter_rgb));
            }
        }
    }
    if let Some((bs, be, brgb)) = left_border_span {
        for y in art_top_y..art_bottom_y {
            for x in bs..be {
                img.put_pixel(x, y, Rgb(brgb));
            }
        }
    }
    let right_margin_start = right_border_span.map(|(_, e, _)| e).unwrap_or(art_right_x);
    if right_margin_start < pill_x2 {
        for y in pill_y1..pill_y2 {
            for x in right_margin_start..pill_x2 {
                img.put_pixel(x, y, Rgb(side_gutter_rgb));
            }
        }
    }
    if let Some((bs, be, brgb)) = right_border_span {
        for y in art_top_y..art_bottom_y {
            for x in bs..be {
                img.put_pixel(x, y, Rgb(brgb));
            }
        }
    }

    // 3. Reconstruct artwork region strictly inside `[art_left_x..art_right_x, art_top_y..art_bottom_y)`.
    //    Context bounds are capped at panel borders so white gutter NEVER bleeds into artwork.
    if art_bottom_y > art_top_y + 4 && art_right_x > art_left_x + 4 {
        let art_rect = BBox::new(
            art_left_x as i32,
            art_top_y as i32,
            (art_right_x - art_left_x) as i32,
            (art_bottom_y - art_top_y) as i32,
        );
        let ctx_left = if left_margin_end > pill_x1 { art_left_x } else { 0 };
        let ctx_right = if right_margin_start < pill_x2 { art_right_x } else { w };
        let ctx_top = if has_top_gutter { art_top_y } else { 0 };
        let ctx_bot = if has_bottom_gutter { art_bottom_y } else { h };
        let ctx_bounds = BBox::new(
            ctx_left as i32,
            ctx_top as i32,
            ctx_right.saturating_sub(ctx_left) as i32,
            ctx_bot.saturating_sub(ctx_top) as i32,
        );
        let handled = inpaint_fn
            .as_deref_mut()
            .is_some_and(|f| f(img, art_rect, ctx_bounds));

        if !handled {
            // Fallback row-bleed reconstruction (sample from panel art side, never from gutter side!)
            let ref_y = if has_top_gutter && !has_bottom_gutter {
                (art_bottom_y + 2).min(h.saturating_sub(1))
            } else {
                art_top_y.saturating_sub(2)
            };
            for y in art_top_y..art_bottom_y {
                for x in art_left_x..art_right_x {
                    let edge_px = *img.get_pixel(x, ref_y);
                    let left_px = if art_left_x > ctx_left + 2 {
                        Some(*img.get_pixel(art_left_x - 2, y))
                    } else {
                        None
                    };
                    let right_px = if art_right_x + 2 < ctx_right {
                        Some(*img.get_pixel(art_right_x + 2, y))
                    } else {
                        None
                    };
                    let px = match (left_px, right_px) {
                        (Some(l), Some(r)) => {
                            let tx =
                                (x - art_left_x) as f32 / (art_right_x - art_left_x).max(1) as f32;
                            let hr = l[0] as f32 * (1.0 - tx) + r[0] as f32 * tx;
                            let hg = l[1] as f32 * (1.0 - tx) + r[1] as f32 * tx;
                            let hb = l[2] as f32 * (1.0 - tx) + r[2] as f32 * tx;
                            Rgb([
                                (edge_px[0] as f32 * 0.65 + hr * 0.35).round().clamp(0.0, 255.0) as u8,
                                (edge_px[1] as f32 * 0.65 + hg * 0.35).round().clamp(0.0, 255.0) as u8,
                                (edge_px[2] as f32 * 0.65 + hb * 0.35).round().clamp(0.0, 255.0) as u8,
                            ])
                        }
                        (None, Some(r)) => Rgb([
                            (edge_px[0] as f32 * 0.65 + r[0] as f32 * 0.35).round().clamp(0.0, 255.0) as u8,
                            (edge_px[1] as f32 * 0.65 + r[1] as f32 * 0.35).round().clamp(0.0, 255.0) as u8,
                            (edge_px[2] as f32 * 0.65 + r[2] as f32 * 0.35).round().clamp(0.0, 255.0) as u8,
                        ]),
                        (Some(l), None) => Rgb([
                            (edge_px[0] as f32 * 0.65 + l[0] as f32 * 0.35).round().clamp(0.0, 255.0) as u8,
                            (edge_px[1] as f32 * 0.65 + l[1] as f32 * 0.35).round().clamp(0.0, 255.0) as u8,
                            (edge_px[2] as f32 * 0.65 + l[2] as f32 * 0.35).round().clamp(0.0, 255.0) as u8,
                        ]),
                        _ => edge_px,
                    };
                    img.put_pixel(x, y, px);
                }
            }
        }
    }

    // 4. Composite Ryukomik logo cleanly centered over the replaced badge pill footprint
    if let Some(logo) = logo {
        let target_w = ((pill_x2 - pill_x1) as f32 * 0.78).round().clamp(160.0, 290.0) as u32;
        let target_h = ((pill_y2 - pill_y1) as f32 * 0.92).round().clamp(44.0, 100.0) as u32;
        let scale = (target_w as f32 / logo.width() as f32)
            .min(target_h as f32 / logo.height() as f32)
            .min(1.0);
        let nw = ((logo.width() as f32 * scale).round() as u32).max(1);
        let nh = ((logo.height() as f32 * scale).round() as u32).max(1);
        let scaled = imageops::resize(logo, nw, nh, FilterType::Lanczos3);

        let cx = (pill_x1 + pill_x2) / 2;
        let cy = (pill_y1 + pill_y2) / 2;
        let ox = cx.saturating_sub(nw / 2).min(w.saturating_sub(nw));
        let oy = cy.saturating_sub(nh / 2).min(h.saturating_sub(nh));
        alpha_blend_rgba(img, &scaled, ox, oy, 0.96);
    }
    true
}

/// Erase a visually matched textless raw logo box (e.g. Vortex red emblem or custom PNG template),
/// preserving any top/bottom white/black gutters and dark panel borders, and reconstructing artwork
/// underneath using LaMa ONNX (`inpaint_fn`) with a safe row-bleed fallback.
fn erase_visual_logo_rect(
    img: &mut RgbImage,
    rect: BBox,
    logo: Option<&RgbaImage>,
    inpaint_fn: &mut Option<PillInpaintFn<'_>>,
) -> bool {
    let (w, h) = img.dimensions();
    let b = rect.clamp(w, h);
    if b.width < 12 || b.height < 12 {
        return false;
    }
    let x1 = b.x as u32;
    let y1 = b.y as u32;
    let x2 = b.right() as u32;
    let y2 = b.bottom() as u32;
    let mid_y = ((y1 + y2) / 2).clamp(y1, y2);

    // Check bottom gutter
    let mut bottom_gutter_start_y = y2;
    let mut bottom_gutter_rgb = [255u8, 255, 255];
    {
        let mut run_len = 0u32;
        let mut run_start = y2;
        let mut run_color: Option<[u8; 3]> = None;
        for y in mid_y..(y2 + 12).min(h) {
            if let Some(bg) = row_gutter_color_outside_span(img, y, x1, x2) {
                if run_color == Some(bg) {
                    run_len += 1;
                } else {
                    run_color = Some(bg);
                    run_start = y;
                    run_len = 1;
                }
                if run_len >= 5 {
                    bottom_gutter_start_y = run_start.min(y2);
                    bottom_gutter_rgb = bg;
                    break;
                }
            } else {
                run_len = 0;
                run_color = None;
            }
        }
    }

    // Check top gutter
    let mut top_gutter_end_y = y1;
    let mut top_gutter_rgb = [255u8, 255, 255];
    {
        let mut run_len = 0u32;
        let mut run_bottom = y1;
        let mut run_color: Option<[u8; 3]> = None;
        for y in (y1.saturating_sub(12)..=mid_y.min(h.saturating_sub(1))).rev() {
            if let Some(bg) = row_gutter_color_outside_span(img, y, x1, x2) {
                if run_color == Some(bg) {
                    run_len += 1;
                } else {
                    run_color = Some(bg);
                    run_bottom = y + 1;
                    run_len = 1;
                }
                if run_len >= 5 {
                    top_gutter_end_y = run_bottom.max(y1).min(y2);
                    top_gutter_rgb = bg;
                    break;
                }
            } else {
                run_len = 0;
                run_color = None;
            }
        }
    }

    let has_bottom_gutter = bottom_gutter_start_y < y2;
    let has_top_gutter = top_gutter_end_y > y1;

    let mut art_bottom_y = bottom_gutter_start_y;
    if has_bottom_gutter {
        for y in bottom_gutter_start_y..y2 {
            for x in x1..x2 {
                img.put_pixel(x, y, Rgb(bottom_gutter_rgb));
            }
        }
        let scan_start = bottom_gutter_start_y.saturating_sub(6).max(y1);
        for y in (scan_start..bottom_gutter_start_y).rev() {
            if let Some(border_rgb) = row_dark_border_outside_span(img, y, x1, x2) {
                for x in x1..x2 {
                    img.put_pixel(x, y, Rgb(border_rgb));
                }
                art_bottom_y = y;
            } else if bottom_gutter_start_y - y >= 3 {
                break;
            }
        }
    }

    let mut art_top_y = top_gutter_end_y;
    if has_top_gutter {
        for y in y1..top_gutter_end_y {
            for x in x1..x2 {
                img.put_pixel(x, y, Rgb(top_gutter_rgb));
            }
        }
        let scan_end = (top_gutter_end_y + 6).min(art_bottom_y);
        for y in top_gutter_end_y..scan_end {
            if let Some(border_rgb) = row_dark_border_outside_span(img, y, x1, x2) {
                for x in x1..x2 {
                    img.put_pixel(x, y, Rgb(border_rgb));
                }
                art_top_y = y + 1;
            } else if y - top_gutter_end_y >= 2 {
                break;
            }
        }
    }

    if art_bottom_y > art_top_y + 4 {
        let art_rect = BBox::new(
            x1 as i32,
            art_top_y as i32,
            (x2 - x1) as i32,
            (art_bottom_y - art_top_y) as i32,
        );
        let ctx_top = if has_top_gutter { art_top_y } else { 0 };
        let ctx_bot = if has_bottom_gutter { art_bottom_y } else { h };
        let ctx_bounds = BBox::new(0, ctx_top as i32, w as i32, ctx_bot.saturating_sub(ctx_top) as i32);
        let handled = inpaint_fn
            .as_deref_mut()
            .is_some_and(|f| f(img, art_rect, ctx_bounds));
        if !handled {
            if let Some((fill_rgb, max_std)) = sample_ring_uniformity(img, x1, art_top_y, x2, art_bottom_y) {
                if max_std <= 28.0 {
                    for y in art_top_y..art_bottom_y {
                        for x in x1..x2 {
                            img.put_pixel(x, y, Rgb(fill_rgb));
                        }
                    }
                }
            }
        }
    }

    if let Some(logo) = logo {
        let target_w = ((x2 - x1) as f32 * 0.78).round().clamp(140.0, 260.0) as u32;
        let target_h = ((y2 - y1) as f32 * 0.88).round().clamp(40.0, 92.0) as u32;
        let scale = (target_w as f32 / logo.width() as f32)
            .min(target_h as f32 / logo.height() as f32)
            .min(1.0);
        let nw = ((logo.width() as f32 * scale).round() as u32).max(1);
        let nh = ((logo.height() as f32 * scale).round() as u32).max(1);
        let scaled = imageops::resize(logo, nw, nh, FilterType::Lanczos3);
        let cx = (x1 + x2) / 2;
        let cy = (y1 + y2) / 2;
        let ox = cx.saturating_sub(nw / 2).min(w.saturating_sub(nw));
        let oy = cy.saturating_sub(nh / 2).min(h.saturating_sub(nh));
        alpha_blend_rgba(img, &scaled, ox, oy, 0.96);
    }
    true
}

/// Fill `[y_start, y_end)` with clean dark studio backdrop and center Ryukomik's `banner.png`.
fn paint_ryukomik_banner_region(
    img: &mut RgbImage,
    y_start: u32,
    y_end: u32,
    banner_path: &Path,
) {
    let (w, h) = img.dimensions();
    let y1 = y_start.min(h);
    let y2 = y_end.min(h);
    if y2 <= y1 + 16 {
        return;
    }
    let region_h = y2 - y1;
    // Match dark Ryukomik banner backdrop (#09070f)
    let bg = Rgb([9, 7, 15]);
    for y in y1..y2 {
        for x in 0..w {
            img.put_pixel(x, y, bg);
        }
    }

    if let Some(banner) = load_cached_banner(banner_path) {
        let scale = (w as f32 / banner.width() as f32).min(region_h as f32 / banner.height() as f32);
        let nw = ((banner.width() as f32 * scale).round() as u32).clamp(1, w);
        let nh = ((banner.height() as f32 * scale).round() as u32).clamp(1, region_h);
        let resized = imageops::resize(&banner, nw, nh, FilterType::Triangle);
        let ox = (w - nw) / 2;
        let oy = y1 + (region_h - nh) / 2;
        imageops::replace(img, &resized, ox as i64, oy as i64);
    }
}

fn load_cached_banner(banner_path: &Path) -> Option<RgbImage> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    if banner_path.as_os_str().is_empty() {
        return None;
    }
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<RgbImage>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = banner_path.to_path_buf();
    if let Ok(guard) = cache.lock() {
        if let Some(found) = guard.get(&key) {
            return found.clone();
        }
    }
    let loaded = image::open(banner_path).ok().map(|im| im.to_rgb8());
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, loaded.clone());
    }
    loaded
}

fn find_uniform_gutter_down(img: &RgbImage, start_y: u32, end_y: u32, min_rows: u32) -> Option<u32> {
    let mut run = 0u32;
    let mut run_start = start_y;
    for y in start_y..end_y.min(img.height()) {
        if is_full_row_uniform(img, y) {
            if run == 0 {
                run_start = y;
            }
            run += 1;
            if run >= min_rows {
                return Some(run_start);
            }
        } else {
            run = 0;
        }
    }
    None
}

fn find_uniform_gutter_up(img: &RgbImage, start_y: u32, end_y: u32, min_rows: u32) -> Option<u32> {
    let mut run = 0u32;
    let mut run_bottom = end_y;
    for y in (start_y..end_y.min(img.height())).rev() {
        if is_full_row_uniform(img, y) {
            if run == 0 {
                run_bottom = y + 1;
            }
            run += 1;
            if run >= min_rows {
                return Some(run_bottom);
            }
        } else {
            run = 0;
        }
    }
    None
}

fn is_full_row_uniform(img: &RgbImage, y: u32) -> bool {
    let w = img.width();
    if w == 0 || y >= img.height() {
        return false;
    }
    let mut all_white = true;
    let mut all_black = true;
    for x in (0..w).step_by(4) {
        let p = img.get_pixel(x, y);
        if p[0] < 244 || p[1] < 244 || p[2] < 244 {
            all_white = false;
        }
        if p[0] > 18 || p[1] > 18 || p[2] > 18 {
            all_black = false;
        }
        if !all_white && !all_black {
            return false;
        }
    }
    all_white || all_black
}

/// Check if pixels on row `y` OUTSIDE `[span_x1, span_x2)` are uniform white or black gutter.
fn row_gutter_color_outside_span(
    img: &RgbImage,
    y: u32,
    span_x1: u32,
    span_x2: u32,
) -> Option<[u8; 3]> {
    let w = img.width();
    let mut samples = 0usize;
    let mut all_white = true;
    let mut all_black = true;
    for x in (0..w).step_by(6) {
        if x >= span_x1 && x < span_x2 {
            continue;
        }
        let p = img.get_pixel(x, y);
        samples += 1;
        if p[0] < 242 || p[1] < 242 || p[2] < 242 {
            all_white = false;
        }
        if p[0] > 18 || p[1] > 18 || p[2] > 18 {
            all_black = false;
        }
        if !all_white && !all_black {
            return None;
        }
    }
    if samples < 8 {
        return None;
    }
    if all_white {
        Some([255, 255, 255])
    } else if all_black {
        Some([0, 0, 0])
    } else {
        None
    }
}

/// Check if pixels on row `y` OUTSIDE `[span_x1, span_x2)` form a dark panel border line
/// (at least 85% of sampled pixels dark with luma <= 55).
fn row_dark_border_outside_span(
    img: &RgbImage,
    y: u32,
    span_x1: u32,
    span_x2: u32,
) -> Option<[u8; 3]> {
    let w = img.width();
    let mut samples = 0usize;
    let mut dark = 0usize;
    let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
    for x in (0..w).step_by(6) {
        if x >= span_x1 && x < span_x2 {
            continue;
        }
        let p = img.get_pixel(x, y);
        samples += 1;
        let luma = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
        if luma <= 55.0 {
            dark += 1;
            sr += p[0] as u64;
            sg += p[1] as u64;
            sb += p[2] as u64;
        }
    }
    if samples >= 8 && dark * 100 >= samples * 85 {
        let d = dark.max(1) as u64;
        Some([(sr / d) as u8, (sg / d) as u8, (sb / d) as u8])
    } else {
        None
    }
}

fn load_trimmed_outlined_logo(logo_path: &Path) -> Option<RgbaImage> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    if logo_path.as_os_str().is_empty() {
        return None;
    }
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<RgbaImage>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = logo_path.to_path_buf();
    if let Ok(guard) = cache.lock() {
        if let Some(found) = guard.get(&key) {
            return found.clone();
        }
    }

    let computed = (|| -> Option<RgbaImage> {
        let raw = image::open(logo_path).ok()?.to_rgba8();
        let (w, h) = raw.dimensions();
        let (mut min_x, mut max_x) = (w, 0u32);
        let (mut min_y, mut max_y) = (h, 0u32);
        for y in 0..h {
            for x in 0..w {
                if raw.get_pixel(x, y)[3] > 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        if min_x > max_x || min_y > max_y {
            return Some(raw);
        }
        let mut trimmed =
            imageops::crop_imm(&raw, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1).to_image();
        // Pre-downscale giant source watermarks once (e.g. 1085x359 -> 360x119) before outlining
        // since mid-page stamps render at 160-290px wide; ~10x faster outlining & per-pill resize.
        if trimmed.width() > 360 {
            let nh = ((trimmed.height() as f32 * (360.0 / trimmed.width() as f32)).round() as u32)
                .max(1);
            trimmed = imageops::resize(&trimmed, 360, nh, FilterType::Lanczos3);
        }
        let (tw, th) = trimmed.dimensions();
        let pad = 5u32;
        let mut canvas = RgbaImage::from_pixel(tw + pad * 2, th + pad * 2, Rgba([0, 0, 0, 0]));
        imageops::overlay(&mut canvas, &trimmed, pad as i64, pad as i64);
        let mut outlined = RgbaImage::from_pixel(canvas.width(), canvas.height(), Rgba([0, 0, 0, 0]));
        let r = 2i32;
        for y in 0..canvas.height() {
            for x in 0..canvas.width() {
                let mut max_a = 0u8;
                'outer: for dy in -r..=r {
                    let ny = y as i32 + dy;
                    if ny < 0 || ny >= canvas.height() as i32 {
                        continue;
                    }
                    for dx in -r..=r {
                        if dx * dx + dy * dy > r * r {
                            continue;
                        }
                        let nx = x as i32 + dx;
                        if nx < 0 || nx >= canvas.width() as i32 {
                            continue;
                        }
                        let a = canvas.get_pixel(nx as u32, ny as u32)[3];
                        if a > max_a {
                            max_a = a;
                            if max_a == 255 {
                                break 'outer;
                            }
                        }
                    }
                }
                if max_a > 16 {
                    outlined.put_pixel(x, y, Rgba([0, 0, 0, max_a]));
                }
            }
        }
        imageops::overlay(&mut outlined, &canvas, 0, 0);
        Some(outlined)
    })();

    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, computed.clone());
    }
    computed
}

fn alpha_blend_rgba(dst: &mut RgbImage, src: &RgbaImage, ox: u32, oy: u32, opacity: f32) {
    let (dw, dh) = dst.dimensions();
    for ly in 0..src.height() {
        let dy = oy + ly;
        if dy >= dh {
            continue;
        }
        for lx in 0..src.width() {
            let dx = ox + lx;
            if dx >= dw {
                continue;
            }
            let p = src.get_pixel(lx, ly);
            let a = (p[3] as f32 / 255.0) * opacity;
            if a <= 0.005 {
                continue;
            }
            let bg = dst.get_pixel(dx, dy);
            let r = (bg[0] as f32 * (1.0 - a) + p[0] as f32 * a).round().clamp(0.0, 255.0) as u8;
            let g = (bg[1] as f32 * (1.0 - a) + p[1] as f32 * a).round().clamp(0.0, 255.0) as u8;
            let b = (bg[2] as f32 * (1.0 - a) + p[2] as f32 * a).round().clamp(0.0, 255.0) as u8;
            dst.put_pixel(dx, dy, Rgb([r, g, b]));
        }
    }
}

/// Append Ryukomik's full-width outro banner (`assets/branding/banner.png`) cleanly below `img`,
/// scaled to match `img.width()` exactly while preserving aspect ratio. Returns appended height in px.
pub fn append_ryukomik_outro_banner(img: &mut RgbImage, banner_path: &Path) -> u32 {
    let (w, h) = img.dimensions();
    if w < 100 || h == 0 {
        return 0;
    }
    let Some(banner) = load_cached_banner(banner_path) else {
        return 0;
    };
    let bw = banner.width().max(1);
    let bh = banner.height().max(1);
    let target_h = ((bh as f32 * (w as f32 / bw as f32)).round() as u32).clamp(40, 1200);
    let resized = imageops::resize(&banner, w, target_h, FilterType::Lanczos3);
    let mut combined = RgbImage::new(w, h.saturating_add(target_h));
    imageops::replace(&mut combined, img, 0, 0);
    imageops::replace(&mut combined, &resized, 0, h as i64);
    *img = combined;
    target_h
}

/// Stamp Ryukomik's logo cleanly in an empty uniform gutter band (white or black space between
/// panels, avoiding all OCR dialogue bboxes). If a strip/page has no tall empty gutter (e.g. a
/// full-bleed manga page), falls back to an uncluttered corner avoiding OCR text.
fn stamp_ryukomik_in_empty_space(
    img: &mut RgbImage,
    ocr: &OcrResult,
    logo_path: &Path,
) -> bool {
    let (w, h) = img.dimensions();
    if w < 180 || h < 160 {
        return false;
    }
    let Some(logo) = load_trimmed_outlined_logo(logo_path) else {
        return false;
    };

    let target_w = ((w as f32 * 0.28).round() as u32).clamp(150, 240).min(w.saturating_sub(24));
    let scale = (target_w as f32 / logo.width().max(1) as f32).min(1.0);
    let nw = ((logo.width() as f32 * scale).round() as u32).max(1);
    let nh = ((logo.height() as f32 * scale).round() as u32).max(1);
    let scaled = imageops::resize(&logo, nw, nh, FilterType::Lanczos3);

    // Helper: check whether rectangle [x..x+rw, y..y+rh] overlaps any OCR region (+10px margin)
    let overlaps_ocr = |rx: i32, ry: i32, rw: i32, rh: i32| -> bool {
        ocr.regions.iter().any(|r| {
            let ix1 = rx.max(r.bbox.x - 10);
            let iy1 = ry.max(r.bbox.y - 10);
            let ix2 = (rx + rw).min(r.bbox.right() + 10);
            let iy2 = (ry + rh).min(r.bbox.bottom() + 10);
            ix2 > ix1 && iy2 > iy1
        })
    };

    // 1. Scan full-width empty uniform gutters (white or dark space between panels)
    let min_band_h = nh + 16;
    let scan_y1 = (h / 10).min(h.saturating_sub(1));
    let scan_y2 = ((h * 94) / 100).max(scan_y1);
    let mut bands: Vec<(u32, u32)> = Vec::new();
    let mut cur_start: Option<u32> = None;
    for y in scan_y1..scan_y2 {
        let is_empty_gutter = is_full_row_uniform(img, y) && {
            let p = img.get_pixel(w / 2, y);
            let white = p[0] >= 236 && p[1] >= 236 && p[2] >= 236;
            let black = p[0] <= 28 && p[1] <= 28 && p[2] <= 28;
            white || black
        };
        if is_empty_gutter {
            if cur_start.is_none() {
                cur_start = Some(y);
            }
        } else if let Some(s) = cur_start.take() {
            if y - s >= min_band_h {
                bands.push((s, y));
            }
        }
    }
    if let Some(s) = cur_start {
        if scan_y2 - s >= min_band_h {
            bands.push((s, scan_y2));
        }
    }

    // Pick the cleanest empty gutter band that does not overlap OCR text (preferring middle/lower-mid strip)
    let desired_cy = (h as f32) * 0.60;
    let mut best_gutter: Option<(u32, u32, f32)> = None;
    let ox_center = (w.saturating_sub(nw)) / 2;
    for (by1, by2) in bands {
        let oy = by1 + (by2 - by1).saturating_sub(nh) / 2;
        if overlaps_ocr(ox_center as i32, oy as i32, nw as i32, nh as i32) {
            continue;
        }
        let bh = (by2 - by1) as f32;
        let cy = (by1 + by2) as f32 * 0.5;
        let dist_pen = ((cy - desired_cy).abs() / (h.max(1) as f32)) * 80.0;
        let score = bh.min(240.0) - dist_pen;
        if best_gutter.is_none_or(|(_, _, bs)| score > bs) {
            best_gutter = Some((ox_center, oy, score));
        }
    }
    if let Some((ox, oy, _)) = best_gutter {
        alpha_blend_rgba(img, &scaled, ox, oy, 0.95);
        return true;
    }

    // 2. Fallback for full-bleed pages without empty gutters: stamp in an uncluttered corner
    //    (bottom-left -> bottom-right -> top-right -> top-left) avoiding all OCR boxes.
    let margin = 14u32;
    let candidates = [
        (margin, h.saturating_sub(nh + margin)),
        (w.saturating_sub(nw + margin), h.saturating_sub(nh + margin)),
        (w.saturating_sub(nw + margin), margin),
        (margin, margin),
    ];
    for (ox, oy) in candidates {
        if !overlaps_ocr(ox as i32, oy as i32, nw as i32, nh as i32) {
            alpha_blend_rgba(img, &scaled, ox, oy, 0.92);
            return true;
        }
    }
    // Last resort: bottom-left corner
    alpha_blend_rgba(img, &scaled, margin, h.saturating_sub(nh + margin), 0.90);
    true
}

/// Apply branding cleanly: crop raw intro/outro credit cards, erase & replace raw scanlator
/// pills/logos with Ryukomik's logo (or stamp Ryukomik's logo in empty space when raw has no logo),
/// and append Ryukomik's outro banner on the final strip only.
pub fn apply_full_page_branding(
    img: &mut RgbImage,
    ocr: &OcrResult,
    logo_cfg: &LogoStampConfig,
    banner_path: &Path,
) -> BrandingReplaceReport {
    apply_full_page_branding_with_inpaint(img, ocr, logo_cfg, banner_path, None)
}

/// Apply branding cleanly using an optional external inpaint callback (e.g. MI-GAN/LaMa ONNX)
/// for mid-page scanlator pill removal.
/// Mandatory Ryukomik branding rule:
/// - If raw has scanlator pills/logos: clean/inpaint them AND stamp Ryukomik's logo (`logo_cfg.logo_path`)
///   directly over the cleaned spot.
/// - If raw has NO scanlator pills/logos: stamp Ryukomik's logo cleanly in an empty gutter band
///   (or uncluttered corner fallback).
/// - On the final strip (`logo_cfg.enabled`): also append full-width `assets/branding/banner.png`
///   cleanly at the bottom.
pub fn apply_full_page_branding_with_inpaint(
    img: &mut RgbImage,
    ocr: &OcrResult,
    logo_cfg: &LogoStampConfig,
    banner_path: &Path,
    inpaint_fn: Option<PillInpaintFn<'_>>,
) -> BrandingReplaceReport {
    let mut report = replace_scanlator_branding_with_inpaint(
        img,
        ocr,
        &logo_cfg.logo_path,
        banner_path,
        inpaint_fn,
    );
    if report.pills_replaced == 0
        && report.visual_logos_replaced == 0
        && !report.outro_painted_in_place
    {
        report.fallback_logo_stamped =
            stamp_ryukomik_in_empty_space(img, ocr, &logo_cfg.logo_path);
    }
    if logo_cfg.enabled && !report.outro_painted_in_place {
        let appended = append_ryukomik_outro_banner(img, banner_path);
        report.banner_appended_height = appended;
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evascans_dialogue_sentence_is_not_false_positive_credit() {
        assert!(!confirmed_credit("Eva scans the room carefully"));
        assert!(!confirmed_credit("Eva scans"));
        assert!(confirmed_credit("EVASCANS"));
        assert!(confirmed_credit("EvaScans.org"));
        assert!(confirmed_credit("LUACOMIC.ORG"));
        assert!(confirmed_credit("KEN COMICS"));
        assert!(confirmed_credit("Read only at ThunderScans.com"));
        assert!(confirmed_credit("YOU CAN READ THE CHAPTER ON: EN-THUNDERSCANS.COM"));
        assert!(confirmed_credit("READER THAT DOES NOT SUPPORT OUR WEBSITE"));
        assert!(confirmed_credit("RINKO"));
        assert!(confirmed_credit("RINKC"));
        assert!(confirmed_credit("COMICS.COM"));
        assert!(confirmed_credit("OMICS.COM"));
        assert!(confirmed_credit("MIeS.COM"));
        assert!(confirmed_credit("RINKOCOMICS.COM"));
        assert!(confirmed_credit("RINROCOMICS.COM"));
        assert!(confirmed_credit("RINKDCOMICS.COM"));
        assert!(confirmed_credit("RINKO COMCS.COM"));
        assert!(confirmed_credit("RIN KO CONHICS.COM"));
        assert!(confirmed_credit("CS.COM"));
        assert!(confirmed_credit("NYXSCANS.COM"));
        assert!(confirmed_credit("NYXSCANS"));
        assert!(confirmed_credit("mgeko.cc"));
        assert_eq!(
            classify_midpage_credit(BBox::new(100, 12572, 175, 26), "NYXSCANS.COM"),
            MidpageCreditKind::CompactPill
        );
        assert_eq!(
            classify_midpage_credit(BBox::new(73, 1227, 146, 21), "RINROCOMICS.COM"),
            MidpageCreditKind::CompactPill
        );
        assert_eq!(
            classify_midpage_credit(BBox::new(73, 10412, 146, 22), "RINKDCOMICS.COM"),
            MidpageCreditKind::CompactPill
        );
    }

    #[test]
    fn final_strip_appends_banner_and_mid_strip_leaves_height_unchanged() {
        let dir = std::env::temp_dir().join(format!("comic_brand_banner_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let banner_path = dir.join("banner.png");
        let banner = RgbImage::from_pixel(400, 160, Rgb([20, 24, 38]));
        banner.save(&banner_path).unwrap();

        let ocr = OcrResult {
            backend: "test".into(),
            width: 800,
            height: 600,
            region_count: 0,
            regions: vec![],
            text_blocks: vec![],
            seconds: 0.0,
            peak_rss_mb: 0.0,
        };
        let mut mid_img = RgbImage::from_pixel(800, 600, Rgb([255, 255, 255]));
        let mid_cfg = LogoStampConfig {
            enabled: false,
            ..Default::default()
        };
        let mid_rep = apply_full_page_branding(&mut mid_img, &ocr, &mid_cfg, &banner_path);
        assert_eq!(mid_rep.banner_appended_height, 0);
        assert_eq!(mid_img.dimensions(), (800, 600));

        let mut last_img = RgbImage::from_pixel(800, 600, Rgb([255, 255, 255]));
        let last_cfg = LogoStampConfig {
            enabled: true,
            ..Default::default()
        };
        let last_rep = apply_full_page_branding(&mut last_img, &ocr, &last_cfg, &banner_path);
        // 400x160 scaled to width 800 => height 320
        assert_eq!(last_rep.banner_appended_height, 320);
        assert_eq!(last_img.dimensions(), (800, 920));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn floating_rinko_erased_on_white_gutter_and_preserved_on_complex_art() {
        let mut img = RgbImage::from_pixel(400, 320, Rgb([255, 255, 255]));
        // Draw a fake watermark on white gutter at y=40..95
        for y in 40..95 {
            for x in 30..190 {
                img.put_pixel(x, y, Rgb([210, 170, 150]));
            }
        }
        // Draw complex high-contrast hair/art in bottom half (y=160..320) with another watermark at y=200..255
        for y in 160..320 {
            for x in 0..400 {
                let stripe = if (x + y * 3) % 11 < 5 { 35 } else { 220 };
                img.put_pixel(x, y, Rgb([stripe, stripe / 2, stripe / 3]));
            }
        }
        let orig_hair_px = *img.get_pixel(100, 225);

        let ocr = OcrResult {
            width: 400,
            height: 320,
            region_count: 4,
            regions: vec![
                OcrRegion {
                    id: "r1".into(),
                    text: "RINKO".into(),
                    confidence: 1.0,
                    bbox: BBox::new(30, 40, 160, 36),
                    polygon: vec![],
                    angle_deg: 0.0,
                    block_id: None,
                },
                OcrRegion {
                    id: "r2".into(),
                    text: "COMICS.COM".into(),
                    confidence: 1.0,
                    bbox: BBox::new(32, 78, 158, 18),
                    polygon: vec![],
                    angle_deg: 0.0,
                    block_id: None,
                },
                OcrRegion {
                    id: "r3".into(),
                    text: "RINKO".into(),
                    confidence: 1.0,
                    bbox: BBox::new(30, 200, 160, 36),
                    polygon: vec![],
                    angle_deg: 0.0,
                    block_id: None,
                },
                OcrRegion {
                    id: "r4".into(),
                    text: "COMICS.COM".into(),
                    confidence: 1.0,
                    bbox: BBox::new(32, 238, 158, 18),
                    polygon: vec![],
                    angle_deg: 0.0,
                    block_id: None,
                },
            ],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };

        let rep = replace_scanlator_branding(
            &mut img,
            &ocr,
            Path::new("../../assets/branding/watermark.png"),
            Path::new("../../assets/branding/banner.png"),
        );
        // Only the white-gutter watermark should be erased (not the one on hair/complex art)
        assert_eq!(rep.pills_replaced, 1);
        assert_eq!(*img.get_pixel(100, 65), Rgb([255, 255, 255]));
        assert_eq!(*img.get_pixel(100, 225), orig_hair_px);
    }

    #[test]
    fn top_panel_pill_preserves_border_and_pink_panel_below() {
        let mut img = RgbImage::from_pixel(600, 260, Rgb([255, 255, 255]));
        // Black top panel border at y=90..93, pink panel art at y=93..260
        for y in 90..93 {
            for x in 0..600 {
                img.put_pixel(x, y, Rgb([12, 12, 12]));
            }
        }
        for y in 93..260 {
            for x in 0..600 {
                img.put_pixel(x, y, Rgb([244, 185, 192]));
            }
        }
        // Fake orange pill straddling y=78..132, x=20..235
        for y in 78..132 {
            for x in 20..235 {
                img.put_pixel(x, y, Rgb([240, 110, 30]));
            }
        }
        let ocr = OcrResult {
            width: 600,
            height: 260,
            region_count: 1,
            regions: vec![OcrRegion {
                id: "p1".into(),
                text: "RINKOCOMICS.COM".into(),
                confidence: 1.0,
                bbox: BBox::new(88, 102, 132, 20),
                polygon: vec![],
                angle_deg: 0.0,
                block_id: None,
            }],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let rep = replace_scanlator_branding(
            &mut img,
            &ocr,
            Path::new("nonexistent-logo.png"),
            Path::new("nonexistent-banner.png"),
        );
        assert_eq!(rep.pills_replaced, 1);
        // Gutter above border must be white
        assert_eq!(*img.get_pixel(120, 82), Rgb([255, 255, 255]));
        // Top panel border at y=91 must be dark black
        let bpx = img.get_pixel(120, 91);
        assert!(bpx[0] < 30 && bpx[1] < 30 && bpx[2] < 30, "border lost: {bpx:?}");
        // Pink panel below border at y=120 must be pink, NOT white!
        let ppx = img.get_pixel(120, 120);
        assert!(ppx[0] > 210 && ppx[1] < 210 && ppx[2] < 215, "pink art overwritten: {ppx:?}");
    }

    #[test]
    fn midpage_pill_preserves_white_gutter_below_panel_border() {
        let sample = Path::new("../../samples/real-page/p2-mid-pill.png");
        let logo = Path::new("../../assets/branding/watermark.png");
        let banner = Path::new("../../assets/branding/banner.png");
        if !sample.is_file() || !logo.is_file() {
            return;
        }
        let mut img = image::open(sample).unwrap().to_rgb8();
        let (w, h) = img.dimensions();
        let ocr = OcrResult {
            width: w,
            height: h,
            region_count: 2,
            regions: vec![
                OcrRegion {
                    id: "r1".into(),
                    text: "YOU CAN READ THE CHAPTER ON:".into(),
                    confidence: 0.99,
                    bbox: BBox::new(145, 126, 198, 17),
                    polygon: vec![],
                    angle_deg: 0.0,
                    block_id: None,
                },
                OcrRegion {
                    id: "r2".into(),
                    text: "EN-THUNDERSCANS.COM".into(),
                    confidence: 1.0,
                    bbox: BBox::new(143, 141, 200, 17),
                    polygon: vec![],
                    angle_deg: 0.0,
                    block_id: None,
                },
            ],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let rep = replace_scanlator_branding(&mut img, &ocr, logo, banner);
        assert_eq!(rep.pills_replaced, 1);
        // Bottom-left corner under the pill footprint in the white gutter MUST be pure white, not black!
        let px = img.get_pixel(60, 192);
        assert!(
            px[0] > 240 && px[1] > 240 && px[2] > 240,
            "expected pure white gutter under pill, got {:?}",
            px
        );
        let _ = img.save("../../samples/real-page/p2-mid-pill-after.png");
    }

    #[test]
    fn mistscans_pills_detected_including_ocr_to_typo() {
        assert!(confirmed_credit("MistScans.io"));
        assert!(confirmed_credit("MistScans.to"));
        assert!(confirmed_credit("MistScans"));
        assert!(confirmed_credit("Mist Scans.to"));
        assert_eq!(
            classify_midpage_credit(BBox::new(10, 500, 140, 22), "MistScans.to"),
            MidpageCreditKind::WidePill
        );
    }

    #[test]
    fn devil27_dark_warning_intro_and_white_support_card_are_cropped_cleanly() {
        // Reproduces Devil Ch. 27 page-001 (800x2600):
        // y=0..1120 solid dark #101010 ThunderScans WARNING! card with uniform black gaps between lines,
        // y=1120..1500 white section with "READ AT EN-THUNDERSCANS.COM / TO SUPPORT US!",
        // y=1700..2600 actual comic artwork (colored panel).
        let mut img = RgbImage::from_pixel(800, 2600, Rgb([255, 255, 255]));
        for y in 0..1120 {
            for x in 0..800 {
                img.put_pixel(x, y, Rgb([16, 16, 16]));
            }
        }
        // Paint fake white text rows inside warning card & white support card
        for &(y1, y2, c) in &[
            (158u32, 244u32, Rgb([245, 245, 245])),
            (398, 475, Rgb([245, 245, 245])),
            (580, 657, Rgb([245, 245, 245])),
            (731, 858, Rgb([245, 245, 245])),
            (941, 964, Rgb([245, 245, 245])),
            (1225, 1274, Rgb([20, 20, 20])),
            (1311, 1374, Rgb([20, 20, 20])),
        ] {
            for y in y1..y2 {
                for x in 80..720 {
                    img.put_pixel(x, y, c);
                }
            }
        }
        // Drawn comic artwork starting at y=1750
        for y in 1750..2600 {
            for x in 0..800 {
                img.put_pixel(x, y, Rgb([(x % 200) as u8, 120, 190]));
            }
        }

        let mk = |id: &str, text: &str, x: i32, y: i32, w: i32, h: i32| OcrRegion {
            id: id.into(),
            text: text.into(),
            confidence: 0.98,
            bbox: BBox::new(x, y, w, h),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let ocr = OcrResult {
            width: 800,
            height: 2600,
            region_count: 11,
            regions: vec![
                mk("r1", "WARNING!", 86, 158, 661, 86),
                mk("r2", "READER THAT DOES NOT SUPPORT", 36, 398, 720, 29),
                mk("r3", "OUR WEBSITEHAS BEENDETECTED!", 34, 445, 735, 30),
                mk("r4", "PLEASE READ THIS SERiES ON OUR WEBSITE", 76, 580, 631, 28),
                mk("r5", "EN-THUNDERSCANS.COM", 222, 631, 348, 26),
                mk("r6", "to SUPPORt US iN CONTiNUiNG to PUBLiSH", 71, 731, 633, 25),
                mk("r7", "MORE AMAZING SERiES WiTH THE BEST POSSiBLE", 31, 781, 711, 25),
                mk("r8", "QUALITY AND TRANSLATION", 191, 832, 401, 26),
                mk("r9", "- THUNDERSCANS TEAM", 483, 941, 288, 23),
                mk("r10", "READ AT EN-THUNDERSCANS.COM", 72, 1225, 659, 49),
                mk("r11", "TO SUPPORT US!", 186, 1311, 397, 63),
            ],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };

        let rep = replace_scanlator_branding(
            &mut img,
            &ocr,
            Path::new("nonexistent-logo.png"),
            Path::new("nonexistent-banner.png"),
        );
        assert!(rep.intro_replaced, "intro card must be detected");
        assert_eq!(rep.pills_replaced, 0, "intro lines must NOT be stamped as mid-page pills");
        assert!(
            rep.crop_top >= 1375 && rep.crop_top <= 1650,
            "expected clean crop right below support text, got crop_top={}",
            rep.crop_top
        );
        assert_eq!(img.height(), 2600 - rep.crop_top);
        // Top of cropped image should be clean white gutter, NOT black warning card
        assert_eq!(*img.get_pixel(400, 0), Rgb([255, 255, 255]));
    }

    #[test]
    fn outro_credit_card_and_ecomix_are_cropped_cleanly() {
        let mut img = RgbImage::from_pixel(800, 2600, Rgb([255, 255, 255]));
        // Drawn comic artwork in top 1500px
        for y in 0..1500 {
            for x in 0..800 {
                img.put_pixel(x, y, Rgb([60, (x % 180) as u8, 140]));
            }
        }
        // Publisher line in white gutter at y=1680..1760
        for y in 1680..1760 {
            for x in 320..480 {
                img.put_pixel(x, y, Rgb([30, 30, 30]));
            }
        }
        // Dark ThunderScans outro card at y=1900..2600
        for y in 1900..2600 {
            for x in 0..800 {
                img.put_pixel(x, y, Rgb([18, 18, 22]));
            }
        }
        for &(y1, y2) in &[(1980u32, 2020u32), (2060, 2200), (2260, 2400), (2480, 2540)] {
            for y in y1..y2 {
                for x in 140..690 {
                    img.put_pixel(x, y, Rgb([240, 240, 240]));
                }
            }
        }
        let mk = |id: &str, text: &str, x: i32, y: i32, w: i32, h: i32| OcrRegion {
            id: id.into(),
            text: text.into(),
            confidence: 0.99,
            bbox: BBox::new(x, y, w, h),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let ocr = OcrResult {
            width: 800,
            height: 2600,
            region_count: 5,
            regions: vec![
                mk("e1", "ecomix.com", 329, 1740, 142, 20),
                mk("o1", "READ ONLY AT", 117, 1980, 152, 29),
                mk("o2", "THUNDER", 141, 2060, 545, 140),
                mk("o3", "SCANS", 352, 2260, 336, 130),
                mk("o4", "EN-THUNDERSCANS.COM", 435, 2500, 286, 25),
            ],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let rep = replace_scanlator_branding(
            &mut img,
            &ocr,
            Path::new("nonexistent-logo.png"),
            Path::new("nonexistent-banner.png"),
        );
        assert!(rep.outro_replaced, "outro card must be detected");
        assert_eq!(rep.pills_replaced, 0);
        assert!(
            rep.crop_bottom >= 850 && rep.crop_bottom <= 1100,
            "expected both ecomix and outro cropped cleanly, got crop_bottom={}",
            rep.crop_bottom
        );
        assert_eq!(img.height(), 2600 - rep.crop_bottom);
    }

    #[test]
    fn lunatoons_corner_pill_is_detected_and_restores_clean_gutters() {
        assert!(confirmed_credit("LUNATOONS.ORG"));
        assert_eq!(
            classify_midpage_credit(BBox::new(66, 210, 165, 24), "LUNATOONS.ORG"),
            MidpageCreditKind::CompactPill
        );

        // White webtoon page with a grey panel starting at x=28, y=220 with 3px black borders
        let mut img = RgbImage::from_pixel(720, 600, Rgb([255, 255, 255]));
        for y in 220..560 {
            for x in 28..450 {
                img.put_pixel(x, y, Rgb([60, 65, 74]));
            }
        }
        // Crisp 3px black panel border (top y=220..223, left x=28..31)
        for y in 220..223 {
            for x in 28..450 {
                img.put_pixel(x, y, Rgb([10, 10, 10]));
            }
        }
        for y in 220..560 {
            for x in 28..31 {
                img.put_pixel(x, y, Rgb([10, 10, 10]));
            }
        }
        // Stamp black LunaToons pill + left emblem at x=2..238, y=196..252
        for y in 196..252 {
            for x in 2..238 {
                img.put_pixel(x, y, Rgb([5, 5, 5]));
            }
        }

        let ocr = OcrResult {
            width: 720,
            height: 600,
            region_count: 1,
            regions: vec![OcrRegion {
                id: "luna-1".into(),
                text: "LUNATOONS.ORG".into(),
                confidence: 0.99,
                bbox: BBox::new(66, 212, 164, 24),
                polygon: vec![],
                angle_deg: 0.0,
                block_id: None,
            }],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let rep = replace_scanlator_branding(
            &mut img,
            &ocr,
            Path::new("nonexistent-logo.png"),
            Path::new("nonexistent-banner.png"),
        );
        assert_eq!(rep.pills_replaced, 1, "LUNATOONS.ORG pill must be detected and erased");
        // White top gutter above panel border must be pure white again
        assert_eq!(*img.get_pixel(120, 204), Rgb([255, 255, 255]));
        // White left side margin outside panel left border (x=10, y=240) must be pure white again
        assert_eq!(*img.get_pixel(10, 240), Rgb([255, 255, 255]));
        // Panel interior underneath pill must be reconstructed grey (~60,65,74), NOT black pill
        let inner = *img.get_pixel(120, 238);
        assert!(
            inner[0] >= 45 && inner[1] >= 50 && inner[2] >= 55,
            "expected reconstructed grey panel interior, got {:?}",
            inner
        );
    }

    #[test]
    fn mandatory_ryukomik_logo_replaces_raw_pill_and_stamps_empty_gutter_when_no_raw_logo() {
        let logo_path = Path::new("../../assets/branding/watermark.png");
        if !logo_path.is_file() {
            return;
        }
        let cfg = LogoStampConfig {
            enabled: false,
            logo_path: logo_path.to_path_buf(),
            ..Default::default()
        };

        // Case 1: Strip WITH raw LUNATOONS.ORG pill -> must erase pill AND stamp Ryukomik logo there
        let mut img_with_pill = RgbImage::from_pixel(720, 700, Rgb([255, 255, 255]));
        for y in 220..660 {
            for x in 28..692 {
                img_with_pill.put_pixel(x, y, Rgb([60, 65, 74]));
            }
        }
        for y in 196..252 {
            for x in 4..238 {
                img_with_pill.put_pixel(x, y, Rgb([5, 5, 5]));
            }
        }
        let ocr_with_pill = OcrResult {
            width: 720,
            height: 700,
            region_count: 1,
            regions: vec![OcrRegion {
                id: "l1".into(),
                text: "LUNATOONS.ORG".into(),
                confidence: 0.99,
                bbox: BBox::new(66, 212, 164, 24),
                polygon: vec![],
                angle_deg: 0.0,
                block_id: None,
            }],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let rep1 = apply_full_page_branding(
            &mut img_with_pill,
            &ocr_with_pill,
            &cfg,
            Path::new("nonexistent-banner.png"),
        );
        assert_eq!(rep1.pills_replaced, 1);
        assert!(!rep1.fallback_logo_stamped);
        // Purple/white Ryukomik logo pixels must be stamped inside the pill footprint (x=20..240, y=188..260)
        let purple_or_bright = (188..260u32)
            .flat_map(|y| (20..240u32).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let p = img_with_pill.get_pixel(x, y);
                // Purple aura (blue & red significantly above green)
                p[2] > p[1].saturating_add(30) && p[0] > p[1].saturating_add(15)
            })
            .count();
        assert!(
            purple_or_bright >= 150,
            "expected Ryukomik logo stamped over cleaned LUNATOONS pill, purple_px={purple_or_bright}"
        );

        // Case 2: Strip WITHOUT any raw logo -> must stamp Ryukomik logo cleanly in empty white gutter
        let mut img_clean = RgbImage::from_pixel(720, 900, Rgb([255, 255, 255]));
        // Top panel y=20..360, empty white gutter y=360..540 (180px tall!), bottom panel y=540..880
        for y in 20..360 {
            for x in 30..690 {
                img_clean.put_pixel(x, y, Rgb([140, 175, 210]));
            }
        }
        for y in 540..880 {
            for x in 30..690 {
                img_clean.put_pixel(x, y, Rgb([195, 160, 130]));
            }
        }
        let ocr_empty = OcrResult {
            width: 720,
            height: 900,
            region_count: 0,
            regions: vec![],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let rep2 = apply_full_page_branding(
            &mut img_clean,
            &ocr_empty,
            &cfg,
            Path::new("nonexistent-banner.png"),
        );
        assert_eq!(rep2.pills_replaced, 0);
        assert!(rep2.fallback_logo_stamped, "must stamp Ryukomik logo in empty gutter when raw has no logo");
        // Verify logo landed strictly inside the empty white gutter y=360..540 (NOT inside panels)
        let gutter_nonwhite = (370..530u32)
            .flat_map(|y| (200..520u32).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let p = img_clean.get_pixel(x, y);
                p[0] < 240 || p[1] < 240 || p[2] < 240
            })
            .count();
        assert!(
            gutter_nonwhite >= 1500,
            "expected Ryukomik logo stamped inside empty white gutter, nonwhite={gutter_nonwhite}"
        );
        // Both panels stay 100% untouched
        assert_eq!(*img_clean.get_pixel(360, 200), Rgb([140, 175, 210]));
        assert_eq!(*img_clean.get_pixel(360, 700), Rgb([195, 160, 130]));
    }

    #[test]
    fn ch5_divascans_watermark_and_midpage_qr_promo_splice() {
        // Case 2: Divascans.org (with missing dot `Divascansorg`) must be confirmed credit + CompactPill
        assert!(confirmed_credit("Divascansorg"));
        assert!(confirmed_credit("Divascans.org"));
        assert!(confirmed_credit("DIVATOON.COM"));
        assert!(confirmed_credit("FIND US!"));
        assert!(confirmed_credit("THROUGH SCANNING THE"));
        assert!(confirmed_credit("FOLLOWING OR CODE"));
        assert!(confirmed_credit("OUR CURRENT LINKIS:"));
        assert!(confirmed_credit("SCAN ME!"));
        assert_eq!(
            classify_midpage_credit(BBox::new(526, 9658, 236, 55), "Divascansorg"),
            MidpageCreditKind::CompactPill
        );

        // Case 4: Mid-chapter full-width QR promo card bounded by pure white gutters must be
        // detected as `mid_promo_banners` and physically spliced out cleanly!
        let mut img = RgbImage::from_pixel(720, 1400, Rgb([255, 255, 255]));
        // Top comic panel y=40..420
        for y in 40..420u32 {
            for x in 20..700u32 {
                img.put_pixel(x, y, Rgb([110, 140, 170]));
            }
        }
        // White gutter y=420..500 (80px)
        // Mid-chapter QR promo card y=500..880 (380px tall, gray/blue box with QR code)
        for y in 500..880u32 {
            for x in 100..620u32 {
                img.put_pixel(x, y, Rgb([40, 42, 48]));
            }
        }
        // White gutter y=880..960 (80px)
        // Bottom comic panel y=960..1360
        for y in 960..1360u32 {
            for x in 20..700u32 {
                img.put_pixel(x, y, Rgb([180, 150, 130]));
            }
        }
        let mk_reg = |id: &str, text: &str, x: i32, y: i32, w: i32, h: i32| OcrRegion {
            id: id.into(),
            text: text.into(),
            confidence: 0.96,
            bbox: BBox::new(x, y, w, h),
            polygon: vec![],
            angle_deg: 0.0,
            block_id: None,
        };
        let ocr = OcrResult {
            width: 720,
            height: 1400,
            region_count: 7,
            regions: vec![
                mk_reg("d1", "Real comic dialogue above", 120, 180, 260, 28),
                mk_reg("q1", "FIND US!", 300, 520, 120, 28),
                mk_reg("q2", "THROUGH SCANNING THE", 220, 560, 280, 24),
                mk_reg("q3", "FOLLOWING OR CODE", 240, 590, 240, 24),
                mk_reg("q4", "OUR CURRENT LINKIS:", 240, 640, 240, 24),
                mk_reg("q5", "DIVATOON.COM", 250, 675, 220, 28),
                mk_reg("q6", "SCAN ME!", 300, 820, 120, 26),
                mk_reg("d2", "Real comic dialogue below", 120, 1120, 260, 28),
            ],
            seconds: 0.0,
            peak_rss_mb: 0.0,
            backend: "test".into(),
            text_blocks: vec![],
        };
        let bands = detect_credit_card_bands(&img, &ocr);
        assert!(bands.intro_bottom_y.is_none());
        assert!(bands.outro_top_y.is_none());
        assert_eq!(bands.mid_promo_banners, vec![(500, 880)]);

        let rep = replace_scanlator_branding(
            &mut img,
            &ocr,
            Path::new("nonexistent-logo.png"),
            Path::new("nonexistent-banner.png"),
        );
        assert_eq!(rep.spliced_removed_height, 380);
        assert_eq!(rep.pills_replaced, 0, "spliced QR promo text must not be pill-stamped");
        assert_eq!(img.height(), 1400 - 380);
        // Top panel stays intact, bottom panel shifts up cleanly by 380px
        assert_eq!(*img.get_pixel(360, 200), Rgb([110, 140, 170]));
        assert_eq!(*img.get_pixel(360, 960 - 380 + 100), Rgb([180, 150, 130]));
        // Coordinate remapping check
        assert_eq!(map_y_after_crop_and_splice(180, 0, 1400, &rep.spliced_bands), Some(180));
        assert_eq!(map_y_after_crop_and_splice(600, 0, 1400, &rep.spliced_bands), None);
        assert_eq!(map_y_after_crop_and_splice(1120, 0, 1400, &rep.spliced_bands), Some(1120 - 380));
    }
}

