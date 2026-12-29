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
    for y in (b.y as u32)..(b.bottom() as u32).min(h) {
        for x in (b.x as u32)..(b.right() as u32).min(w) {
            let p = reference.get_pixel(x, y);
            let rgb = [p[0], p[1], p[2]];
            let dist = (rgb[0] as i32 - bg[0] as i32).abs()
                + (rgb[1] as i32 - bg[1] as i32).abs()
                + (rgb[2] as i32 - bg[2] as i32).abs();
            if dist >= 85 {
                ink_samples.push(rgb);
            }
        }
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

    // Detect whether the RAW lettering inside `bbox` uses pro scanlation black-core + crisp white halo
    // (very dark ink pixels AND pure-white outline pixels coexisting inside the text box).
    let mut total_px = 0usize;
    let mut dark_ink_px = 0usize;
    let mut pure_white_px = 0usize;
    for y in (b.y as u32)..(b.bottom() as u32).min(h) {
        for x in (b.x as u32)..(b.right() as u32).min(w) {
            total_px += 1;
            let p = reference.get_pixel(x, y);
            let pl = luma([p[0], p[1], p[2]]);
            let max_c = p[0].max(p[1]).max(p[2]);
            let min_c = p[0].min(p[1]).min(p[2]);
            if pl <= 48.0 {
                dark_ink_px += 1;
            }
            if min_c >= 230 && (max_c - min_c) <= 22 {
                pure_white_px += 1;
            }
        }
    }
    let dark_frac = if total_px > 0 { dark_ink_px as f32 / total_px as f32 } else { 0.0 };
    let white_frac = if total_px > 0 { pure_white_px as f32 / total_px as f32 } else { 0.0 };
    let has_black_core_white_halo = dark_frac >= 0.05 && white_frac >= 0.07;

    // Standard flat light bubbles get crisp dark ink with no heavy stroke unless colored or unenclosed on art
    match surface.kind {
        SurfaceKind::FlatLightBubble | SurfaceKind::GradientBubble => {
            let sat = saturation(text_rgb);
            if !surface.is_enclosed && bg_luma < 236.0 {
                // Floating text near a shaded/tinted panel edge gets a clean white halo for pop
                TextStyleColors {
                    text_rgb: if sat > 75 && luma(text_rgb) < 165.0 { text_rgb } else { [15, 15, 15] },
                    stroke_width: 3,
                    stroke_rgb: [255, 255, 255],
                }
            } else if sat > 60 {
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
            text_rgb: if luma(text_rgb) < 185.0 {
                [250, 250, 250]
            } else {
                text_rgb
            },
            stroke_width: 2,
            stroke_rgb: [12, 12, 16],
        },
        SurfaceKind::OrnateFrame | SurfaceKind::Artwork => {
            // Pro Kiryuu/Lumoscomic floating artwork standard:
            // - If original lettering has black core + white halo (most action manhwa), ALWAYS render
            //   crisp jet-black `[14, 14, 18]` with a thick pure-white `[255, 255, 255]` halo!
            // - If original lettering is pure white on dark background without a white halo, render
            //   pure crisp white `[252, 252, 252]` with a thick jet-black `[12, 12, 16]` outline!
            // - Never emit washed-out muddy/beige ink over dark artwork.
            if has_black_core_white_halo {
                TextStyleColors {
                    text_rgb: [14, 14, 18],
                    stroke_width: 4,
                    stroke_rgb: [255, 255, 255],
                }
            } else if bg_luma < 105.0 && white_frac >= 0.05 {
                TextStyleColors {
                    text_rgb: [252, 252, 252],
                    stroke_width: 4,
                    stroke_rgb: [12, 12, 16],
                }
            } else if saturation(text_rgb) > 85 && luma(text_rgb) > 65.0 && luma(text_rgb) < 210.0 {
                // Vivid intentional colored display text (e.g. crimson red / gold title)
                let stroke_rgb = if luma(text_rgb) >= 140.0 { [12, 12, 16] } else { [255, 255, 255] };
                TextStyleColors {
                    text_rgb,
                    stroke_width: 4,
                    stroke_rgb,
                }
            } else if bg_luma < 95.0 {
                TextStyleColors {
                    text_rgb: [252, 252, 252],
                    stroke_width: 4,
                    stroke_rgb: [12, 12, 16],
                }
            } else {
                TextStyleColors {
                    text_rgb: [14, 14, 18],
                    stroke_width: 4,
                    stroke_rgb: [255, 255, 255],
                }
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
