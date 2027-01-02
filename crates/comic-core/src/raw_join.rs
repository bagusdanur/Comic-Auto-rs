use anyhow::{Context, Result};
use image::{RgbImage, imageops};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Lossless source joining for tall webtoon strips without resizing or dropping rows.
/// Direct Rust port of production `raw_join.py` (VERSION = 2).
const JOIN_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceSignatureEntry {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinedSpan {
    pub source: String,
    pub start_y: u32,
    pub end_y: u32,
    pub output_y: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinedPageEntry {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub cut: String,
    pub spans: Vec<JoinedSpan>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinManifest {
    pub version: u32,
    pub max_height: u32,
    pub search_rows: u32,
    pub sources: Vec<SourceSignatureEntry>,
    pub pages: Vec<JoinedPageEntry>,
}

pub fn prepare_joined_inputs(
    paths: &[PathBuf],
    output_dir: &Path,
    max_height: u32,
    search_rows: u32,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(output_dir)?;
    let sources: Vec<SourceSignatureEntry> = paths
        .iter()
        .map(|p| {
            let meta = std::fs::metadata(p)?;
            Ok(SourceSignatureEntry {
                name: p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                size: meta.len(),
            })
        })
        .collect::<Result<_>>()?;

    let manifest_path = output_dir.join("manifest.json");
    if manifest_path.exists() {
        if let Ok(text) = std::fs::read_to_string(&manifest_path) {
            if let Ok(cached) = serde_json::from_str::<JoinManifest>(&text) {
                if cached.version == JOIN_VERSION
                    && cached.max_height == max_height
                    && cached.search_rows == search_rows
                    && cached.sources == sources
                    && cached.pages.iter().all(|p| output_dir.join(&p.name).exists())
                {
                    return Ok(cached.pages.iter().map(|p| output_dir.join(&p.name)).collect());
                }
            }
        }
    }

    let mut pages: Vec<JoinedPageEntry> = Vec::new();
    let mut pending: Option<RgbImage> = None;
    let mut spans: Vec<JoinedSpan> = Vec::new();

    let flush = |pending: &mut Option<RgbImage>,
                 spans: &mut Vec<JoinedSpan>,
                 pages: &mut Vec<JoinedPageEntry>,
                 count: u32,
                 reason: &str|
     -> Result<()> {
        let Some(buf) = pending.take() else {
            return Ok(());
        };
        let width = buf.width();
        let total_h = buf.height();
        let count = count.min(total_h);
        let name = format!("joined-{:03}.png", pages.len() + 1);
        let slice = imageops::crop_imm(&buf, 0, 0, width, count).to_image();
        slice
            .save(output_dir.join(&name))
            .with_context(|| format!("failed to save joined page {name}"))?;

        let mut used = Vec::new();
        let mut left = Vec::new();
        for s in spans.drain(..) {
            let n = s.end_y.saturating_sub(s.start_y);
            let take = count.saturating_sub(s.output_y).min(n);
            if take > 0 {
                used.push(JoinedSpan {
                    source: s.source.clone(),
                    start_y: s.start_y,
                    end_y: s.start_y + take,
                    output_y: s.output_y,
                });
            }
            if take < n {
                left.push(JoinedSpan {
                    source: s.source,
                    start_y: s.start_y + take,
                    end_y: s.end_y,
                    output_y: s.output_y.saturating_sub(count),
                });
            }
        }
        pages.push(JoinedPageEntry {
            name,
            width,
            height: count,
            cut: reason.to_string(),
            spans: used,
        });
        if count < total_h {
            *pending = Some(imageops::crop_imm(&buf, 0, count, width, total_h - count).to_image());
        }
        *spans = left;
        Ok(())
    };

    for path in paths {
        let img = image::open(path)
            .with_context(|| format!("failed to open {}", path.display()))?
            .to_rgb8();
        let src_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        if let Some(ref buf) = pending {
            if buf.width() != img.width() {
                let h = buf.height();
                flush(&mut pending, &mut spans, &mut pages, h, "WIDTH_CHANGE")?;
            }
        }

        let mut offset = 0u32;
        while offset < img.height() {
            let current = pending.as_ref().map(|b| b.height()).unwrap_or(0);
            let take = (max_height.saturating_sub(current)).min(img.height() - offset);
            let part = imageops::crop_imm(&img, 0, offset, img.width(), take).to_image();
            pending = Some(match pending.take() {
                None => part,
                Some(prev) => vstack_rgb(&prev, &part),
            });
            spans.push(JoinedSpan {
                source: src_name.clone(),
                start_y: offset,
                end_y: offset + take,
                output_y: current,
            });
            offset += take;

            if pending.as_ref().map(|b| b.height()).unwrap_or(0) >= max_height {
                let buf = pending.as_ref().unwrap();
                let band_start = max_height.saturating_sub(search_rows).max(1);
                if let Some(cut_y) = find_full_width_gutter(buf, band_start, max_height, 16) {
                    flush(&mut pending, &mut spans, &mut pages, cut_y, "FULL_WIDTH_GUTTER")?;
                } else if let Some(boundary) = spans
                    .iter()
                    .map(|s| s.output_y)
                    .filter(|&y| y >= band_start && y < max_height)
                    .max()
                {
                    flush(
                        &mut pending,
                        &mut spans,
                        &mut pages,
                        boundary,
                        "NO_SAFE_GUTTER_SOURCE_BOUNDARY",
                    )?;
                } else {
                    flush(&mut pending, &mut spans, &mut pages, max_height, "NO_SAFE_GUTTER")?;
                }
            }
        }
    }

    if let Some(ref buf) = pending {
        let h = buf.height();
        flush(&mut pending, &mut spans, &mut pages, h, "END_OF_SOURCE")?;
    }

    let manifest = JoinManifest {
        version: JOIN_VERSION,
        max_height,
        search_rows,
        sources,
        pages: pages.clone(),
    };
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;
    Ok(pages.into_iter().map(|p| output_dir.join(p.name)).collect())
}

fn vstack_rgb(top: &RgbImage, bottom: &RgbImage) -> RgbImage {
    let width = top.width();
    let height = top.height() + bottom.height();
    let mut raw = Vec::with_capacity((width as usize) * (height as usize) * 3);
    raw.extend_from_slice(top.as_raw());
    raw.extend_from_slice(bottom.as_raw());
    RgbImage::from_raw(width, height, raw).expect("vstack_rgb buffer mismatch")
}

/// Find the lowest full-width pure-white (>=248) or pure-black (<=7) horizontal band
/// of at least `min_band_rows` consecutive rows.
fn find_full_width_gutter(
    img: &RgbImage,
    start_y: u32,
    end_y: u32,
    min_band_rows: u32,
) -> Option<u32> {
    let w = img.width() as usize;
    let raw = img.as_raw();
    let mut run_start: Option<u32> = None;
    let mut best: Option<(u32, u32)> = None;

    for y in start_y..end_y.min(img.height()) {
        let row = &raw[(y as usize) * w * 3..(y as usize + 1) * w * 3];
        let all_white = row.iter().all(|&b| b >= 248);
        let all_black = !all_white && row.iter().all(|&b| b <= 7);
        if all_white || all_black {
            if run_start.is_none() {
                run_start = Some(y);
            }
        } else if let Some(s) = run_start.take() {
            if y - s >= min_band_rows {
                best = Some((s, y));
            }
        }
    }
    if let Some(s) = run_start {
        let e = end_y.min(img.height());
        if e - s >= min_band_rows {
            best = Some((s, e));
        }
    }
    best.map(|(a, b)| (a + b) / 2)
}

/// Find the highest (earliest) full-width pure-white (>=248) or pure-black (<=7) horizontal band
/// of at least `min_band_rows` consecutive rows.
fn find_first_full_width_gutter(
    img: &RgbImage,
    start_y: u32,
    end_y: u32,
    min_band_rows: u32,
) -> Option<u32> {
    let w = img.width() as usize;
    let raw = img.as_raw();
    let mut run_start: Option<u32> = None;

    for y in start_y..end_y.min(img.height()) {
        let row = &raw[(y as usize) * w * 3..(y as usize + 1) * w * 3];
        let all_white = row.iter().all(|&b| b >= 248);
        let all_black = !all_white && row.iter().all(|&b| b <= 7);
        if all_white || all_black {
            if run_start.is_none() {
                run_start = Some(y);
            }
        } else if let Some(s) = run_start.take() {
            if y - s >= min_band_rows {
                return Some((s + y) / 2);
            }
        }
    }
    if let Some(s) = run_start {
        let e = end_y.min(img.height());
        if e - s >= min_band_rows {
            return Some((s + e) / 2);
        }
    }
    None
}

fn is_uniform_gutter_row(img: &RgbImage, y: u32) -> bool {
    let w = img.width() as usize;
    let raw = img.as_raw();
    let row = &raw[(y as usize) * w * 3..(y as usize + 1) * w * 3];
    row.iter().all(|&b| b >= 245) || row.iter().all(|&b| b <= 12)
}

/// Find the widest bounded white speech-bubble span `(x1, x2, white_px)` on a single row,
/// bridging dark-ink lettering gaps up to 48px wide inside the bubble.
fn find_bounded_white_bubble_span(img: &RgbImage, y: u32) -> Option<(u32, u32, u32)> {
    let w = img.width();
    if w < 160 || y >= img.height() {
        return None;
    }
    let mut best: Option<(u32, u32, u32)> = None;
    let mut cur_start: Option<u32> = None;
    let mut cur_last_white: u32 = 0;
    let mut cur_white: u32 = 0;
    let mut gap: u32 = 0;

    for x in 0..w {
        let p = img.get_pixel(x, y);
        let is_white = p[0] >= 232 && p[1] >= 232 && p[2] >= 232;
        if is_white {
            if cur_start.is_none() {
                cur_start = Some(x);
                cur_white = 0;
            }
            cur_last_white = x;
            cur_white += 1;
            gap = 0;
        } else if let Some(s) = cur_start {
            gap += 1;
            if gap > 48 {
                let span_w = cur_last_white.saturating_sub(s) + 1;
                if best.is_none_or(|(_, _, bw)| cur_white > bw) && span_w >= 100 {
                    best = Some((s, cur_last_white + 1, cur_white));
                }
                cur_start = None;
                cur_white = 0;
                gap = 0;
            }
        }
    }
    if let Some(s) = cur_start {
        let span_w = cur_last_white.saturating_sub(s) + 1;
        if best.is_none_or(|(_, _, bw)| cur_white > bw) && span_w >= 100 {
            best = Some((s, cur_last_white + 1, cur_white));
        }
    }
    let (x1, x2, white_px) = best?;
    let span_w = x2.saturating_sub(x1);
    // Must be a bounded bubble (<= 92% of page width, not a full-width white gutter) with >=35% white pixels
    if span_w * 100 > w * 92 || white_px * 100 < span_w * 35 {
        return None;
    }
    Some((x1, x2, white_px))
}

fn seam_slices_speech_bubble(top_img: &RgbImage, bot_img: &RgbImage) -> bool {
    let (w1, h1) = top_img.dimensions();
    let (w2, h2) = bot_img.dimensions();
    if w1 != w2 || w1 < 200 || h1 < 64 || h2 < 64 {
        return false;
    }
    if is_uniform_gutter_row(top_img, h1 - 1) || is_uniform_gutter_row(bot_img, 0) {
        return false;
    }
    let Some((tx1, tx2, _)) = find_bounded_white_bubble_span(top_img, h1 - 1) else {
        return false;
    };
    let Some((bx1, bx2, _)) = find_bounded_white_bubble_span(bot_img, 0) else {
        return false;
    };
    let ov1 = tx1.max(bx1);
    let ov2 = tx2.min(bx2);
    if ov2 <= ov1 {
        return false;
    }
    let ov_w = ov2 - ov1;
    let min_w = (tx2 - tx1).min(bx2 - bx1).max(1);
    if ov_w * 100 < min_w * 70 {
        return false;
    }
    // Verify dark lettering strokes sit inside the overlapping bubble span within +-20px of the seam
    let inner_x1 = ov1.saturating_add(12).min(ov2);
    let inner_x2 = ov2.saturating_sub(12).max(inner_x1);
    if inner_x2 <= inner_x1 + 20 {
        return false;
    }
    let mut dark_ink = 0usize;
    for y in h1.saturating_sub(20)..h1 {
        for x in inner_x1..inner_x2 {
            let p = top_img.get_pixel(x, y);
            let l = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            if l <= 110.0 {
                dark_ink += 1;
            }
        }
    }
    for y in 0..20.min(h2) {
        for x in inner_x1..inner_x2 {
            let p = bot_img.get_pixel(x, y);
            let l = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            if l <= 110.0 {
                dark_ink += 1;
            }
        }
    }
    dark_ink >= 15
}

/// Inspect adjacent webtoon strips and losslessly shift any seam that cuts directly through a
/// speech bubble (e.g. `DO YOU THINK` sliced across strip 006 bottom -> strip 007 top) to the
/// nearest uniform full-width white/black gutter within `max_shift` pixels.
/// Leaves all clean strips untouched at their original paths; returns `(updated_paths, healed_count)`.
pub fn rebalance_sliced_bubble_seams(
    paths: &[PathBuf],
    output_dir: &Path,
    max_shift: u32,
) -> Result<(Vec<PathBuf>, usize)> {
    if paths.len() < 2 || max_shift < 32 {
        return Ok((paths.to_vec(), 0));
    }

    let mut out_paths = paths.to_vec();
    let mut healed = 0usize;
    let mut prev_img_cache: Option<(usize, RgbImage)> = None;

    for i in 0..(paths.len() - 1) {
        let top_img = match prev_img_cache.take() {
            Some((idx, im)) if idx == i => im,
            _ => image::open(&out_paths[i])
                .with_context(|| format!("failed to open {}", out_paths[i].display()))?
                .to_rgb8(),
        };
        let (w1, h1) = top_img.dimensions();
        if h1 < 64 || is_uniform_gutter_row(&top_img, h1 - 1) {
            continue;
        }
        let bot_img = image::open(&out_paths[i + 1])
            .with_context(|| format!("failed to open {}", out_paths[i + 1].display()))?
            .to_rgb8();

        if !seam_slices_speech_bubble(&top_img, &bot_img) {
            prev_img_cache = Some((i + 1, bot_img));
            continue;
        }

        let (_w2, h2) = bot_img.dimensions();
        let up_start = h1.saturating_sub(max_shift).max(400.min(h1));
        let up_cut = if h1 > 400 + 24 {
            find_full_width_gutter(&top_img, up_start, h1, 12).map(|y| (y, h1 - y))
        } else {
            None
        };
        let dn_end = max_shift.min(h2.saturating_sub(400));
        let dn_cut = if h2 > 400 + 24 && dn_end >= 12 {
            find_first_full_width_gutter(&bot_img, 0, dn_end, 12).map(|y| (y, y))
        } else {
            None
        };

        let decision = match (up_cut, dn_cut) {
            (Some((uy, ushift)), Some((dy, dshift))) => {
                if ushift <= dshift {
                    Some((true, uy))
                } else {
                    Some((false, dy))
                }
            }
            (Some((uy, _)), None) => Some((true, uy)),
            (None, Some((dy, _))) => Some((false, dy)),
            (None, None) => None,
        };

        let Some((shift_up, cut_y)) = decision else {
            prev_img_cache = Some((i + 1, bot_img));
            continue;
        };

        let (new_top, new_bot) = if shift_up {
            let moved = imageops::crop_imm(&top_img, 0, cut_y, w1, h1 - cut_y).to_image();
            let nt = imageops::crop_imm(&top_img, 0, 0, w1, cut_y).to_image();
            let nb = vstack_rgb(&moved, &bot_img);
            (nt, nb)
        } else {
            let moved = imageops::crop_imm(&bot_img, 0, 0, w1, cut_y).to_image();
            let nt = vstack_rgb(&top_img, &moved);
            let nb = imageops::crop_imm(&bot_img, 0, cut_y, w1, h2 - cut_y).to_image();
            (nt, nb)
        };

        std::fs::create_dir_all(output_dir)?;
        let name_top = out_paths[i]
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{:03}.png", i + 1));
        let name_bot = out_paths[i + 1]
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{:03}.png", i + 2));
        let path_top = output_dir.join(name_top);
        let path_bot = output_dir.join(name_bot);
        new_top
            .save(&path_top)
            .with_context(|| format!("failed to save seam-rebalanced {}", path_top.display()))?;
        new_bot
            .save(&path_bot)
            .with_context(|| format!("failed to save seam-rebalanced {}", path_bot.display()))?;
        out_paths[i] = path_top;
        out_paths[i + 1] = path_bot;
        healed += 1;
        prev_img_cache = Some((i + 1, new_bot));
    }

    Ok((out_paths, healed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn joins_and_cuts_at_white_gutter() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("01.png");
        let p2 = dir.path().join("02.png");
        let mut img1 = RgbImage::from_pixel(100, 60, Rgb([40, 80, 120]));
        // White gutter rows 40..60
        for y in 40..60 {
            for x in 0..100 {
                img1.put_pixel(x, y, Rgb([255, 255, 255]));
            }
        }
        let img2 = RgbImage::from_pixel(100, 60, Rgb([100, 50, 20]));
        img1.save(&p1).unwrap();
        img2.save(&p2).unwrap();

        let out = prepare_joined_inputs(&[p1, p2], &dir.path().join("joined"), 80, 40).unwrap();
        assert_eq!(out.len(), 2);
        let d1 = image::image_dimensions(&out[0]).unwrap();
        let d2 = image::image_dimensions(&out[1]).unwrap();
        assert_eq!(d1.0, 100);
        assert_eq!(d1.1 + d2.1, 120);
        // Cut should happen right at middle of white gutter (y=50)
        assert_eq!(d1.1, 50);
    }

    #[test]
    fn rebalances_sliced_speech_bubble_seam_to_clean_gutter() {
        // Reproduces In Her Eyes Ch. 9 strip 006/007: white speech bubble sliced right across
        // the bottom of strip 1 and top of strip 2 inside a solid black panel gutter!
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("006.png");
        let p2 = dir.path().join("007.png");

        let mut img1 = RgbImage::from_pixel(720, 600, Rgb([0, 0, 0]));
        // Artwork panel at top (y=0..440), solid black gutter y=440..520, white bubble dome y=520..600
        for y in 0..440 {
            for x in 0..720 {
                img1.put_pixel(x, y, Rgb([120, 140, 160]));
            }
        }
        for y in 520..600 {
            for x in 240..660 {
                img1.put_pixel(x, y, Rgb([255, 255, 255]));
            }
        }
        // Sliced dark text strokes right at bottom edge of strip 1 (`DO YOU THINK` top half)
        for y in 585..600 {
            for x in 340..560 {
                if (x / 6) % 2 == 0 {
                    img1.put_pixel(x, y, Rgb([10, 10, 10]));
                }
            }
        }

        let mut img2 = RgbImage::from_pixel(720, 600, Rgb([0, 0, 0]));
        // Bottom half of bubble y=0..180, then artwork panel y=220..600
        for y in 0..180 {
            for x in 240..660 {
                img2.put_pixel(x, y, Rgb([255, 255, 255]));
            }
        }
        for y in 0..14 {
            for x in 340..560 {
                if (x / 6) % 2 == 0 {
                    img2.put_pixel(x, y, Rgb([10, 10, 10]));
                }
            }
        }
        for y in 220..600 {
            for x in 0..720 {
                img2.put_pixel(x, y, Rgb([90, 100, 120]));
            }
        }

        img1.save(&p1).unwrap();
        img2.save(&p2).unwrap();

        let (rebalanced, healed) =
            rebalance_sliced_bubble_seams(&[p1, p2], &dir.path().join("seam-fixed"), 480).unwrap();
        assert_eq!(healed, 1, "expected sliced bubble seam to be healed");
        let d1 = image::image_dimensions(&rebalanced[0]).unwrap();
        let d2 = image::image_dimensions(&rebalanced[1]).unwrap();
        assert_eq!(d1.1 + d2.1, 1200, "rebalancing must be strictly lossless");
        // Cut must move cleanly into solid black gutter y=440..520 (~y=480), so strip 1 ends pure black!
        assert!(d1.1 >= 440 && d1.1 <= 520, "expected cut inside black gutter 440..520, got {}", d1.1);
        let fixed1 = image::open(&rebalanced[0]).unwrap().to_rgb8();
        assert!(is_uniform_gutter_row(&fixed1, fixed1.height() - 1));
    }
}
