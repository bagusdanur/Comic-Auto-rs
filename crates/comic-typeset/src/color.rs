use comic_core::{BBox, SurfaceKind, SurfaceRegion};
use image::RgbImage;

#[derive(Debug, Clone, Copy)]
pub struct TextStyleColors {
    pub text_rgb: [u8; 3],
    pub stroke_width: u32,
    pub stroke_rgb: [u8; 3],
}

/// Sample source glyph ink color and decide legible contrast + pastel halo stroke.
/// Mirrors production `source_text_color.py` + commit `b5754c6` (dark-bubble contrast & pastel halo).
pub fn extract_source_colors(
    reference: &RgbImage,
    bbox: BBox,
    surface: &SurfaceRegion,
) -> TextStyleColors {
    let (w, h) = reference.dimensions();
    let b = bbox.clamp(w, h);
    let bg = surface.fill_rgb;
    let bg_luma = luma(bg);

    let mut ink_samples: Vec<[u8; 3]> = Vec::new();
    let mut bright_white_px = 0usize;
    let mut dark_outline_px = 0usize;
    let mut total_px = 0usize;
    for y in (b.y as u32)..(b.bottom() as u32).min(h) {
        for x in (b.x as u32)..(b.right() as u32).min(w) {
            let p = reference.get_pixel(x, y);
            let rgb = [p[0], p[1], p[2]];
            total_px += 1;
            let min_c = rgb[0].min(rgb[1]).min(rgb[2]);
            let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
            let px_luma = luma(rgb);
            if min_c >= 218 && max_c.saturating_sub(min_c) <= 28 {
                bright_white_px += 1;
            } else if px_luma <= 105.0 {
                dark_outline_px += 1;
            }
            let dist = (rgb[0] as i32 - bg[0] as i32).abs()
                + (rgb[1] as i32 - bg[1] as i32).abs()
                + (rgb[2] as i32 - bg[2] as i32).abs();
            if dist >= 85 {
                ink_samples.push(rgb);
            }
        }
    }

    // White-fill + dark-outline subtitle/karaoke lyrics on bright/medium video/artwork backgrounds:
    // preserve white fill + crisp dark outline instead of flipping to black text!
    if matches!(surface.kind, SurfaceKind::Artwork | SurfaceKind::OrnateFrame)
        && total_px >= 100
        && bright_white_px >= 40
        && dark_outline_px >= 40
        && bright_white_px * 100 >= total_px * 6
        && bg_luma < 215.0
    {
        return TextStyleColors {
            text_rgb: [250, 250, 250],
            stroke_width: 3,
            stroke_rgb: [28, 32, 38],
        };
    }

    let mut text_rgb = if !ink_samples.is_empty() {
        median_rgb(&mut ink_samples)
    } else if surface.is_dark {
        [248, 248, 248]
    } else {
        [15, 15, 15]
    };

    // Enforce high readability contrast against background fill
    let text_luma = luma(text_rgb);
    if (text_luma - bg_luma).abs() < 90.0 {
        text_rgb = if surface.is_dark || bg_luma < 120.0 {
            [248, 248, 248]
        } else {
            [15, 15, 15]
        };
    }

    // Standard flat light bubbles get crisp dark ink with no heavy stroke unless colored
    match surface.kind {
        SurfaceKind::FlatLightBubble | SurfaceKind::GradientBubble => {
            let sat = saturation(text_rgb);
            if sat > 60 {
                // Colored / pastel-halo lettering gets subtle white halo for crispness
                TextStyleColors {
                    text_rgb,
                    stroke_width: 2,
                    stroke_rgb: [255, 255, 255],
                }
            } else {
                TextStyleColors {
                    text_rgb: [15, 15, 15],
                    stroke_width: 0,
                    stroke_rgb: [255, 255, 255],
                }
            }
        }
        SurfaceKind::FlatDarkBubble => TextStyleColors {
            text_rgb: if luma(text_rgb) < 180.0 {
                [248, 248, 248]
            } else {
                text_rgb
            },
            stroke_width: 2,
            stroke_rgb: [12, 12, 16],
        },
        SurfaceKind::OrnateFrame | SurfaceKind::Artwork => {
            let stroke_rgb = if luma(text_rgb) >= 140.0 {
                [14, 14, 18]
            } else {
                [250, 250, 250]
            };
            TextStyleColors {
                text_rgb,
                stroke_width: 3,
                stroke_rgb,
            }
        }
        SurfaceKind::SourceCredit => TextStyleColors {
            text_rgb: [15, 15, 15],
            stroke_width: 0,
            stroke_rgb: [255, 255, 255],
        },
    }
}

fn luma(rgb: [u8; 3]) -> f32 {
    0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32
}

fn saturation(rgb: [u8; 3]) -> u8 {
    rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2])
}

fn median_rgb(samples: &mut [[u8; 3]]) -> [u8; 3] {
    let mid = samples.len() / 2;
    let mut rs: Vec<u8> = samples.iter().map(|p| p[0]).collect();
    let mut gs: Vec<u8> = samples.iter().map(|p| p[1]).collect();
    let mut bs: Vec<u8> = samples.iter().map(|p| p[2]).collect();
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    [rs[mid], gs[mid], bs[mid]]
}
