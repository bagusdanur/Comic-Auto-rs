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
}
