use anyhow::{Context, Result, anyhow};
use comic_core::{QualityReport, RemovalReport, TypesetReport};
use image::{RgbImage, imageops::{self, FilterType}};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

/// Maximum height per WebP image (WebP format hard limit is 16383 px).
const MAX_WEBP_SLICE_HEIGHT: u32 = 16380;

/// Compute balanced vertical slice heights `(y, slice_h)` so tall strips exceeding WebP's
/// 16383px limit never leave a tiny blank orphan sliver (e.g. 16200 + 42px).
fn balanced_webp_slices(height: u32) -> Vec<(u32, u32)> {
    if height <= MAX_WEBP_SLICE_HEIGHT {
        return vec![(0, height)];
    }
    let parts = height.div_ceil(MAX_WEBP_SLICE_HEIGHT).max(2);
    let chunk = height.div_ceil(parts);
    let mut out = Vec::with_capacity(parts as usize);
    let mut y = 0u32;
    while y < height {
        let slice_h = chunk.min(height - y);
        out.push((y, slice_h));
        y += slice_h;
    }
    out
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PageCrop {
    pub crop_top: u32,
    pub crop_bottom: u32,
}

/// Validate Quality V2 invariants across input/cleaned/typeset outputs.
pub fn validate_quality_v2(
    input_dims: [u32; 2],
    output_dims: [u32; 2],
    removal: &RemovalReport,
    typeset: &TypesetReport,
) -> QualityReport {
    let mut reasons = Vec::new();
    let dimensions_match = input_dims == output_dims;
    if !dimensions_match {
        reasons.push("DIMENSION_MISMATCH".to_string());
    }
    if removal.outside_mask_changed_pixels > 0 {
        reasons.push("OUTSIDE_MASK_PIXEL_LEAK".to_string());
    }
    let typeset_count = typeset.results.iter().filter(|r| r.status == "TYPESET").count();
    let preserved_count = typeset.results.iter().filter(|r| r.status == "PRESERVED").count();
    let unfit_count = typeset
        .results
        .iter()
        .filter(|r| r.reason.as_deref() == Some("UNFIT_SOURCE_RESTORED"))
        .count();
    let review_count = typeset.results.iter().filter(|r| r.status == "NEEDS_REVIEW").count();
    if review_count > 0 {
        reasons.push("TYPESET_NEEDS_REVIEW".to_string());
    }

    QualityReport {
        status: if reasons.is_empty() {
            "PASS".to_string()
        } else {
            "REVIEW".to_string()
        },
        review_reasons: reasons,
        dimensions_match,
        outside_mask_changed_pixels: removal.outside_mask_changed_pixels,
        preserved_count,
        unfit_count,
        typeset_count,
    }
}

/// Crop top/bottom safely without ever producing an empty image.
pub fn apply_vertical_crop(img: &RgbImage, crop: PageCrop) -> RgbImage {
    let (w, h) = img.dimensions();
    if (crop.crop_top == 0 && crop.crop_bottom == 0) || h <= 1 {
        return img.clone();
    }
    let top = crop.crop_top.min(h.saturating_sub(1));
    let bottom = crop.crop_bottom.min(h.saturating_sub(top + 1));
    let new_h = h.saturating_sub(top + bottom).max(1);
    imageops::crop_imm(img, 0, top, w, new_h).to_image()
}

/// Render a cached JPEG preview for the dashboard (`GET /api/images/:id/preview`).
/// Replaces Python `review_render.py preview`.
pub fn render_preview_jpeg(
    source: &Path,
    destination: &Path,
    max_width: u32,
    crop: PageCrop,
) -> Result<()> {
    let raw = image::open(source)
        .with_context(|| format!("failed to open preview source {}", source.display()))?
        .to_rgb8();
    let cropped = apply_vertical_crop(&raw, crop);
    let (w, h) = cropped.dimensions();
    let resized = if w > max_width && max_width > 0 {
        let new_h = ((h as f64 * (max_width as f64 / w as f64)).round() as u32).max(1);
        imageops::resize(&cropped, max_width, new_h, FilterType::Triangle)
    } else {
        cropped
    };
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = std::fs::File::create(destination)?;
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 86);
    encoder.encode_image(&resized)?;
    Ok(())
}

/// Encode an RGB image as lossy WebP (quality 92) bytes.
pub fn encode_webp_bytes(img: &RgbImage, quality: f32) -> Result<Vec<u8>> {
    let encoder = webp::Encoder::from_rgb(img.as_raw(), img.width(), img.height());
    let mem = encoder.encode(quality);
    Ok(mem.to_vec())
}

/// Export a single page download (`.webp` if <= 16380px tall, otherwise `.zip` of balanced WebP slices).
/// Replaces `review_render.py page`.
pub fn export_single_page_download(
    source: &Path,
    dest_dir: &Path,
    crop: PageCrop,
) -> Result<PathBuf> {
    std::fs::create_dir_all(dest_dir)?;
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "page".to_string());
    let raw = image::open(source)
        .with_context(|| format!("failed to open {}", source.display()))?
        .to_rgb8();
    let cropped = apply_vertical_crop(&raw, crop);
    let (w, h) = cropped.dimensions();

    if h <= MAX_WEBP_SLICE_HEIGHT {
        let out_path = dest_dir.join(format!("{stem}.webp"));
        let bytes = encode_webp_bytes(&cropped, 92.0)?;
        std::fs::write(&out_path, bytes)?;
        return Ok(out_path);
    }

    let zip_path = dest_dir.join(format!("{stem}.zip"));
    let file = std::fs::File::create(&zip_path)?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (idx, (y, slice_h)) in balanced_webp_slices(h).into_iter().enumerate() {
        let slice = imageops::crop_imm(&cropped, 0, y, w, slice_h).to_image();
        let bytes = encode_webp_bytes(&slice, 92.0)?;
        zip.start_file(format!("{stem}_part{:02}.webp", idx + 1), opts)?;
        zip.write_all(&bytes)?;
    }
    zip.finish()?;
    Ok(zip_path)
}

/// Build the chapter deliverable `chapter-translated.zip` with WebP pages (auto-splitting tall strips).
/// Replaces `webp_archive.py` and `review_render.py archive`.
pub fn build_chapter_webp_archive(
    pages: &[PathBuf],
    crops: &HashMap<String, PageCrop>,
    destination_zip: &Path,
) -> Result<usize> {
    if pages.is_empty() {
        return Err(anyhow!("cannot build chapter archive with zero pages"));
    }
    if let Some(parent) = destination_zip.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = destination_zip.with_extension("zip.tmp");
    let file = std::fs::File::create(&tmp_path)?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    let mut entry_count = 0usize;
    for (idx, page) in pages.iter().enumerate() {
        let raw = image::open(page)
            .with_context(|| format!("failed to open page {}", page.display()))?
            .to_rgb8();
        let fname = page
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let crop = crops
            .get(&fname)
            .or_else(|| crops.get(&page.to_string_lossy().to_string()))
            .copied()
            .unwrap_or_default();
        let cropped = apply_vertical_crop(&raw, crop);
        let (w, h) = cropped.dimensions();

        if h <= MAX_WEBP_SLICE_HEIGHT {
            let bytes = encode_webp_bytes(&cropped, 92.0)?;
            zip.start_file(format!("{:03}.webp", idx + 1), opts)?;
            zip.write_all(&bytes)?;
            entry_count += 1;
        } else {
            for (pidx, (y, slice_h)) in balanced_webp_slices(h).into_iter().enumerate() {
                let slice = imageops::crop_imm(&cropped, 0, y, w, slice_h).to_image();
                let bytes = encode_webp_bytes(&slice, 92.0)?;
                zip.start_file(format!("{:03}_part{:02}.webp", idx + 1, pidx + 1), opts)?;
                zip.write_all(&bytes)?;
                entry_count += 1;
            }
        }
    }

    zip.finish()?;
    std::fs::rename(&tmp_path, destination_zip)?;
    Ok(entry_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn builds_chapter_webp_zip_and_preview() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("001.png");
        let img = RgbImage::from_pixel(600, 900, Rgb([200, 180, 160]));
        img.save(&p1).unwrap();

        let prev = dir.path().join("preview.jpg");
        render_preview_jpeg(&p1, &prev, 300, PageCrop { crop_top: 50, crop_bottom: 50 }).unwrap();
        let (pw, ph) = image::image_dimensions(&prev).unwrap();
        assert_eq!(pw, 300);
        assert_eq!(ph, 400);

        let zip_path = dir.path().join("chapter-translated.zip");
        let count = build_chapter_webp_archive(&[p1], &HashMap::new(), &zip_path).unwrap();
        assert_eq!(count, 1);
        assert!(zip_path.is_file());
    }
}
