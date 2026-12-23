use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};
use comic_core::BBox;

/// Normalize typography and drop any glyph unsupported by `font` (`GlyphId(0)`)
/// so CC Wild Words never renders tofu (`□`) boxes for `~`, `—`, `–`, `{}`, `♥`, etc.
pub fn sanitize_text_for_font(font: &FontArc, text: &str) -> String {
    let mut mapped = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '~' | '～' | '〜' => mapped.push_str("..."),
            '…' => mapped.push_str("..."),
            '—' | '–' | '―' | '−' => mapped.push('-'),
            '‘' | '’' | '‚' | '`' | '´' => mapped.push('\''),
            '“' | '”' | '„' => mapped.push('"'),
            '{' => mapped.push('('),
            '}' => mapped.push(')'),
            '·' | '•' | '・' => mapped.push('.'),
            '\u{00A0}' | '\u{200B}' | '\u{FEFF}' => mapped.push(' '),
            '♥' | '♡' | '★' | '☆' | '♪' | '♫' => {}
            other => mapped.push(other),
        }
    }

    // Collapse 4+ consecutive dots (e.g. `~.` or `.~`) down to `...`
    let mut collapsed = String::with_capacity(mapped.len());
    let mut dot_run = 0usize;
    for ch in mapped.chars() {
        if ch == '.' {
            dot_run += 1;
            if dot_run <= 3 {
                collapsed.push('.');
            }
        } else {
            dot_run = 0;
            collapsed.push(ch);
        }
    }

    // Final hard safety net: strip any non-whitespace char missing from the font cmap (`GlyphId(0)`)
    let mut out = String::with_capacity(collapsed.len());
    for ch in collapsed.chars() {
        if ch == '\n' || ch.is_whitespace() || font.glyph_id(ch) != GlyphId(0) {
            out.push(ch);
        }
    }

    // Clean up redundant spaces per line while preserving explicit line breaks
    out.split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

impl TextAlign {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Center,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FittedTextLayout {
    pub font_size: u32,
    pub lines: Vec<String>,
    pub line_height: f32,
    pub line_spacing: f32,
    pub total_height: f32,
    pub max_line_width: f32,
}

/// Measure pixel width of a single line with kerning using `ab_glyph`.
pub fn measure_line_width(font: &FontArc, scale: PxScale, line: &str) -> f32 {
    let scaled = font.as_scaled(scale);
    let mut width = 0.0f32;
    let mut prev = None;
    for ch in line.chars() {
        let gid = scaled.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, gid);
        }
        width += scaled.h_advance(gid);
        prev = Some(gid);
    }
    width
}

/// Word-wrap text into lines that fit within `max_width`, splitting overly long words cleanly
/// (fixes commit `b5754c6` long-word wrap overflow).
pub fn wrap_text(font: &FontArc, scale: PxScale, text: &str, max_width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let mut current = String::new();
        for word in words {
            if current.is_empty() {
                if measure_line_width(font, scale, word) <= max_width {
                    current.push_str(word);
                } else {
                    // Break oversized word cleanly with hyphenation
                    let pieces = break_long_word(font, scale, word, max_width);
                    for (idx, p) in pieces.iter().enumerate() {
                        if idx + 1 < pieces.len() {
                            lines.push(p.clone());
                        } else {
                            current = p.clone();
                        }
                    }
                }
            } else {
                let candidate = format!("{current} {word}");
                if measure_line_width(font, scale, &candidate) <= max_width {
                    current = candidate;
                } else {
                    lines.push(current);
                    if measure_line_width(font, scale, word) <= max_width {
                        current = word.to_string();
                    } else {
                        let pieces = break_long_word(font, scale, word, max_width);
                        current = String::new();
                        for (idx, p) in pieces.iter().enumerate() {
                            if idx + 1 < pieces.len() {
                                lines.push(p.clone());
                            } else {
                                current = p.clone();
                            }
                        }
                    }
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    lines
}

fn break_long_word(font: &FontArc, scale: PxScale, word: &str, max_width: f32) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    for ch in word.chars() {
        let mut next = cur.clone();
        next.push(ch);
        let test = format!("{next}-");
        if !cur.is_empty() && measure_line_width(font, scale, &test) > max_width {
            cur.push('-');
            parts.push(cur);
            cur = ch.to_string();
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// Find the largest legible font size in `[min_font_size, max_font_size]` that fits inside
/// `(avail_w, avail_h)`. Uses production **5% line spacing** (`max(1, round(size * 0.05))`).
/// Pass 1 strictly avoids breaking/hyphenating words (e.g. keeps "KEHAKIMAN" whole);
/// Pass 2 falls back to hyphenated wrapping only if no unhyphenated size fits.
pub fn fit_text_in_box(
    font: &FontArc,
    text: &str,
    avail_w: f32,
    avail_h: f32,
    min_font_size: u32,
    max_font_size: u32,
    line_spacing_ratio: f32,
) -> Option<FittedTextLayout> {
    if avail_w < 12.0 || avail_h < 10.0 || text.trim().is_empty() {
        return None;
    }
    let min_fs = min_font_size.max(8);
    let max_fs = max_font_size.max(min_fs);

    for allow_hyphenation in [false, true] {
        for fs in (min_fs..=max_fs).rev() {
            let scale = PxScale::from(fs as f32);
            if !allow_hyphenation {
                // Reject this font size if any single word exceeds avail_w
                let any_word_too_wide = text
                    .split_whitespace()
                    .any(|w| measure_line_width(font, scale, w) > avail_w);
                if any_word_too_wide {
                    continue;
                }
            }
            let lines = wrap_text(font, scale, text, avail_w);
            if lines.is_empty() {
                continue;
            }
            let max_w = lines
                .iter()
                .map(|l| measure_line_width(font, scale, l))
                .fold(0.0f32, f32::max);
            if max_w > avail_w + 1.0 {
                continue;
            }
            let scaled = font.as_scaled(scale);
            let line_h = (scaled.ascent() - scaled.descent()).max(fs as f32 * 0.92);
            // Production rule (`HANDOFF.md`): line spacing = 5% of font size (`max(1, round(size * 0.05))`)
            let spacing = (fs as f32 * line_spacing_ratio).round().max(1.0);
            let total_h =
                line_h * lines.len() as f32 + spacing * (lines.len().saturating_sub(1)) as f32;
            if total_h <= avail_h + 1.0 {
                return Some(FittedTextLayout {
                    font_size: fs,
                    lines,
                    line_height: line_h,
                    line_spacing: spacing,
                    total_height: total_h,
                    max_line_width: max_w,
                });
            }
        }
    }
    None
}

/// Compute the vertical plateau center of a bubble interior mask (`>= 55%` of max row width).
/// Mirrors production `_vertical_band_center` in `typeset_engine_v5.py`, and is 100% immune
/// to empty-mask NaN crashes (`ValueError: cannot convert float NaN to integer`).
pub fn vertical_band_center(interior_bbox: BBox, mask: Option<&[u8]>) -> (f32, f32) {
    let fallback_cx = interior_bbox.center_x() as f32;
    let fallback_cy = interior_bbox.center_y() as f32;

    let Some(mask) = mask else {
        return (fallback_cx, fallback_cy);
    };
    let w = interior_bbox.width.max(0) as usize;
    let h = interior_bbox.height.max(0) as usize;
    if w == 0 || h == 0 || mask.len() < w * h {
        return (fallback_cx, fallback_cy);
    }

    let mut row_spans: Vec<(usize, usize, usize)> = Vec::with_capacity(h); // (y, width, center_x)
    let mut max_w = 0usize;
    for y in 0..h {
        let row = &mask[y * w..(y + 1) * w];
        let first = row.iter().position(|&v| v > 0);
        let last = row.iter().rposition(|&v| v > 0);
        if let (Some(l), Some(r)) = (first, last) {
            let rw = r - l + 1;
            max_w = max_w.max(rw);
            row_spans.push((y, rw, (l + r) / 2));
        }
    }

    if max_w == 0 || row_spans.is_empty() {
        return (fallback_cx, fallback_cy);
    }

    let threshold = ((max_w as f32) * 0.55).ceil() as usize;
    let plateau: Vec<(usize, usize)> = row_spans
        .into_iter()
        .filter(|&(_, rw, _)| rw >= threshold)
        .map(|(y, _, cx)| (y, cx))
        .collect();

    if plateau.is_empty() {
        return (fallback_cx, fallback_cy);
    }

    let y_min = plateau.first().unwrap().0 as f32;
    let y_max = plateau.last().unwrap().0 as f32;
    let mean_cx = plateau.iter().map(|&(_, cx)| cx as f32).sum::<f32>() / plateau.len() as f32;

    (
        interior_bbox.x as f32 + mean_cx,
        interior_bbox.y as f32 + (y_min + y_max) * 0.5,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_band_center_handles_empty_mask_without_nan() {
        let b = BBox::new(10, 20, 100, 80);
        let empty = vec![0u8; 100 * 80];
        let (cx, cy) = vertical_band_center(b, Some(&empty));
        assert!(cx.is_finite() && cy.is_finite());
        assert_eq!((cx, cy), (60.0, 60.0));
    }

    #[test]
    fn vertical_band_center_targets_wide_plateau() {
        let b = BBox::new(0, 0, 100, 100);
        let mut mask = vec![0u8; 100 * 100];
        // Narrow tail at bottom (y=70..100, width 20) + wide oval body at y=10..70 (width 80)
        for y in 10..70 {
            for x in 10..90 {
                mask[y * 100 + x] = 255;
            }
        }
        for y in 70..100 {
            for x in 40..60 {
                mask[y * 100 + x] = 255;
            }
        }
        let (cx, cy) = vertical_band_center(b, Some(&mask));
        assert!((cx - 49.5).abs() < 2.0);
        assert!((cy - 39.5).abs() < 2.0, "should center in wide body, got cy={cy}");
    }
}
