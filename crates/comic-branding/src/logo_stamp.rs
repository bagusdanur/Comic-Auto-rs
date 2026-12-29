use anyhow::{Context, Result};
use comic_core::AppConfig;
use image::{Rgba, RgbaImage, RgbImage, imageops::{self, FilterType}};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct LogoStampConfig {
    pub enabled: bool,
    pub logo_path: PathBuf,
    pub opacity: f32,
    pub width_pct: f32,
    pub min_width: u32,
    pub max_width: u32,
    pub corner: String,
    pub outline_width: u32,
    pub outline_rgb: [u8; 3],
}

impl From<&AppConfig> for LogoStampConfig {
    fn from(cfg: &AppConfig) -> Self {
        Self {
            enabled: cfg.logo_stamp_enabled,
            logo_path: cfg.logo_stamp_path.clone(),
            opacity: cfg.logo_stamp_opacity,
            width_pct: cfg.logo_stamp_width_pct,
            min_width: cfg.logo_stamp_min_width,
            max_width: cfg.logo_stamp_max_width,
            corner: cfg.logo_stamp_corner.clone(),
            outline_width: cfg.logo_stamp_outline,
            outline_rgb: cfg.logo_stamp_outline_rgb,
        }
    }
}

/// Pure-Rust port of production `logo_stamp.py`:
/// - Trims transparent padding from `watermark.png`
/// - Resizes with Lanczos3 to `width_pct` clamped `[min_width, max_width]`
/// - Draws crisp dark outline behind logo silhouette
/// - Applies opacity and composites in bottom-left or bottom-right with clamped webtoon margin
pub fn stamp_logo_in_memory(image: &mut RgbImage, cfg: &LogoStampConfig) -> Result<bool> {
    if !cfg.enabled || !cfg.logo_path.is_file() {
        return Ok(false);
    }
    let (img_w, img_h) = image.dimensions();
    if img_w < 64 || img_h < 64 {
        return Ok(false);
    }

    let raw_logo = image::open(&cfg.logo_path)
        .with_context(|| format!("failed to open logo {}", cfg.logo_path.display()))?
        .to_rgba8();
    let trimmed = trim_transparent_bbox(&raw_logo);
    if trimmed.width() == 0 || trimmed.height() == 0 {
        return Ok(false);
    }

    let max_target_w = ((img_w as f32 * cfg.width_pct).round() as u32)
        .clamp(cfg.min_width, cfg.max_width)
        .min(img_w.saturating_sub(20).max(16));
    let max_target_h = ((img_h as f32 * 0.30).round() as u32).max(16);

    let scale = (max_target_w as f32 / trimmed.width() as f32)
        .min(max_target_h as f32 / trimmed.height() as f32)
        .min(1.0);
    let new_w = ((trimmed.width() as f32 * scale).round() as u32).max(1);
    let new_h = ((trimmed.height() as f32 * scale).round() as u32).max(1);
    let resized = imageops::resize(&trimmed, new_w, new_h, FilterType::Lanczos3);

    let outline_px = if cfg.outline_width > 0 {
        ((cfg.outline_width as f32 * new_w as f32 / 520.0).round() as u32).max(2)
    } else {
        0
    };
    let outlined = apply_silhouette_outline(&resized, outline_px, cfg.outline_rgb);

    let margin_x = ((img_w as f32 * 0.02).round() as u32).max(10);
    let margin_y = ((img_h as f32 * 0.015).round() as u32).clamp(10, 48);
    let x = if cfg.corner == "right" {
        img_w.saturating_sub(outlined.width() + margin_x)
    } else {
        margin_x
    };
    let y = img_h.saturating_sub(outlined.height() + margin_y);

    let opacity = cfg.opacity.clamp(0.05, 1.0);
    for ly in 0..outlined.height() {
        let dy = y + ly;
        if dy >= img_h {
            continue;
        }
        for lx in 0..outlined.width() {
            let dx = x + lx;
            if dx >= img_w {
                continue;
            }
            let lp = outlined.get_pixel(lx, ly);
            let a = (lp[3] as f32 / 255.0) * opacity;
            if a <= 0.005 {
                continue;
            }
            let bg = image.get_pixel(dx, dy);
            let r = (bg[0] as f32 * (1.0 - a) + lp[0] as f32 * a).round().clamp(0.0, 255.0) as u8;
            let g = (bg[1] as f32 * (1.0 - a) + lp[1] as f32 * a).round().clamp(0.0, 255.0) as u8;
            let b = (bg[2] as f32 * (1.0 - a) + lp[2] as f32 * a).round().clamp(0.0, 255.0) as u8;
            image.put_pixel(dx, dy, image::Rgb([r, g, b]));
        }
    }

    Ok(true)
}

pub fn stamp_logo_on_file(target: &Path, cfg: &LogoStampConfig) -> Result<bool> {
    if !cfg.enabled || !cfg.logo_path.is_file() {
        return Ok(false);
    }
    let mut img = image::open(target)
        .with_context(|| format!("failed to open {}", target.display()))?
        .to_rgb8();
    let changed = stamp_logo_in_memory(&mut img, cfg)?;
    if changed {
        img.save(target)?;
    }
    Ok(changed)
}

fn trim_transparent_bbox(img: &RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    let (mut min_x, mut max_x) = (w, 0u32);
    let (mut min_y, mut max_y) = (h, 0u32);
    for y in 0..h {
        for x in 0..w {
            if img.get_pixel(x, y)[3] > 0 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return img.clone();
    }
    imageops::crop_imm(img, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1).to_image()
}

fn apply_silhouette_outline(logo: &RgbaImage, radius: u32, color: [u8; 3]) -> RgbaImage {
    if radius == 0 {
        return logo.clone();
    }
    let (w, h) = logo.dimensions();
    let r = radius as i32;
    let r2 = r * r;
    let mut canvas = RgbaImage::from_pixel(w, h, Rgba([color[0], color[1], color[2], 0]));

    // Dilate alpha silhouette by circular kernel
    for y in 0..h {
        for x in 0..w {
            let mut max_a = 0u8;
            'search: for dy in -r..=r {
                let ny = y as i32 + dy;
                if ny < 0 || ny >= h as i32 {
                    continue;
                }
                for dx in -r..=r {
                    if dx * dx + dy * dy > r2 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    if nx < 0 || nx >= w as i32 {
                        continue;
                    }
                    let a = logo.get_pixel(nx as u32, ny as u32)[3];
                    if a > max_a {
                        max_a = a;
                        if max_a == 255 {
                            break 'search;
                        }
                    }
                }
            }
            if max_a > 16 {
                canvas.put_pixel(x, y, Rgba([color[0], color[1], color[2], max_a]));
            }
        }
    }

    // Alpha-composite original logo on top of outline silhouette
    imageops::overlay(&mut canvas, logo, 0, 0);
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn stamps_ryukomik_watermark_onto_page() {
        let logo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/branding/watermark.png");
        let cfg = LogoStampConfig {
            enabled: true,
            logo_path: logo,
            opacity: 0.95,
            width_pct: 0.30,
            min_width: 180,
            max_width: 520,
            corner: "left".into(),
            outline_width: 6,
            outline_rgb: [0, 0, 0],
        };
        let mut page = RgbImage::from_pixel(800, 1200, Rgb([240, 240, 240]));
        let changed = stamp_logo_in_memory(&mut page, &cfg).unwrap();
        assert!(changed);
        // Bottom-left region should have modified pixels
        let mut diff = 0usize;
        for y in 950..1200 {
            for x in 0..350 {
                if *page.get_pixel(x, y) != Rgb([240, 240, 240]) {
                    diff += 1;
                }
            }
        }
        assert!(diff > 500, "watermark should visibly stamp onto bottom-left");
    }
}
