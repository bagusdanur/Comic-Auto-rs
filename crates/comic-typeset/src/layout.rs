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
    /// Optional per-line horizontal center X (in image coordinates) derived from curved bubble contour.
    pub line_centers_x: Option<Vec<f32>>,
}

/// Format a short exclamation/shout inside a tall vertical column box (`h >= w * 2.4 && h >= 160`)
/// by stacking upright characters vertically (e.g. `"TIDAAAK..."` -> `T / I / D / A / A / A / K / ...`),
/// matching raw vertical webtoon exclamation typography instead of cramping tiny horizontal text.
pub fn fit_vertical_stacked_exclamation(
    font: &FontArc,
    text: &str,
    box_w: f32,
    box_h: f32,
) -> Option<FittedTextLayout> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.split_whitespace().count() > 2 || trimmed.chars().count() > 18 {
        return None;
    }
    let mut lines: Vec<String> = Vec::new();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if matches!(c, '.' | '!' | '?') {
            let mut run = String::new();
            while i < chars.len() && matches!(chars[i], '.' | '!' | '?') {
                run.push(chars[i]);
                i += 1;
            }
            lines.push(run);
        } else {
            lines.push(c.to_string());
            i += 1;
        }
    }
    if lines.len() < 3 {
        return None;
    }
    let max_w = (box_w * 0.86).max(20.0);
    let max_h = (box_h * 0.90).max(60.0);
    for fs in (16..=52).rev() {
        let scale = PxScale::from(fs as f32);
        let scaled = font.as_scaled(scale);
        let lh = (scaled.ascent() - scaled.descent()).max(fs as f32 * 0.95);
        let ls = (lh * 0.18).max(3.0);
        let total_h = lh * lines.len() as f32 + ls * (lines.len().saturating_sub(1)) as f32;
        if total_h > max_h {
            continue;
        }
        let mut widest = 0.0f32;
        for line in &lines {
            let w = measure_line_width(font, scale, line);
            widest = widest.max(w);
        }
        if widest <= max_w {
            return Some(FittedTextLayout {
                font_size: fs,
                lines,
                line_height: lh,
                line_spacing: ls,
                total_height: total_h,
                max_line_width: widest,
                line_centers_x: None,
            });
        }
    }
    None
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

/// Word-wrap `text` into at most `line_widths.len()` lines where line `i` fits within `line_widths[i]`.
/// Returns `None` if words overflow the available contour bands.
fn wrap_text_to_line_widths(
    font: &FontArc,
    scale: PxScale,
    text: &str,
    line_widths: &[f32],
    allow_hyphenation: bool,
) -> Option<Vec<String>> {
    if line_widths.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = Vec::with_capacity(line_widths.len());
    for para in text.split('\n') {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let mut current = String::new();
        for word in words {
            let line_idx = lines.len();
            if line_idx >= line_widths.len() {
                return None;
            }
            let cap = line_widths[line_idx];
            if current.is_empty() {
                if measure_line_width(font, scale, word) <= cap {
                    current.push_str(word);
                } else if allow_hyphenation {
                    let pieces = break_long_word(font, scale, word, cap);
                    for (idx, p) in pieces.iter().enumerate() {
                        if idx + 1 < pieces.len() {
                            lines.push(p.clone());
                            if lines.len() >= line_widths.len() {
                                return None;
                            }
                        } else {
                            current = p.clone();
                        }
                    }
                } else {
                    return None;
                }
            } else {
                let candidate = format!("{current} {word}");
                if measure_line_width(font, scale, &candidate) <= cap {
                    current = candidate;
                } else {
                    lines.push(current);
                    let next_idx = lines.len();
                    if next_idx >= line_widths.len() {
                        return None;
                    }
                    let next_cap = line_widths[next_idx];
                    if measure_line_width(font, scale, word) <= next_cap {
                        current = word.to_string();
                    } else if allow_hyphenation {
                        let pieces = break_long_word(font, scale, word, next_cap);
                        current = String::new();
                        for (idx, p) in pieces.iter().enumerate() {
                            if idx + 1 < pieces.len() {
                                lines.push(p.clone());
                                if lines.len() >= line_widths.len() {
                                    return None;
                                }
                            } else {
                                current = p.clone();
                            }
                        }
                    } else {
                        return None;
                    }
                }
            }
        }
        if !current.is_empty() {
            if lines.len() >= line_widths.len() {
                return None;
            }
            lines.push(current);
        }
    }
    if lines.is_empty() || lines.len() > line_widths.len() {
        return None;
    }
    Some(lines)
}

/// Bubble-shape-aware oval/contour text layout:
/// Measures the true horizontal interior chord of `mask` at each candidate line's vertical band
/// so top & bottom lines curve naturally inside oval/round speech bubbles (diamond/oval silhouette)
/// without clipping corners or needlessly shrinking the font.
/// Returns `None` for flat rectangular boxes (caller falls back to `fit_text_in_box`).
#[allow(clippy::too_many_arguments)]
pub fn fit_text_in_bubble_contour(
    font: &FontArc,
    text: &str,
    interior_bbox: BBox,
    mask: &[u8],
    anchor_cy: f32,
    min_font_size: u32,
    max_font_size: u32,
    line_spacing_ratio: f32,
) -> Option<FittedTextLayout> {
    if text.trim().is_empty() {
        return None;
    }
    let mw = interior_bbox.width.max(0) as usize;
    let mh = interior_bbox.height.max(0) as usize;
    if mw < 56 || mh < 44 || mask.len() < mw * mh {
        return None;
    }

    // 1. Precompute per-row LONGEST CONTIGUOUS horizontal interior run [left, right].
    //    Using the longest contiguous run (instead of first..last) ensures jagged shout-bubble
    //    spikes or double-bubble concave notches NEVER get bridged as fake interior width!
    let mut spans: Vec<Option<(usize, usize)>> = Vec::with_capacity(mh);
    let mut max_span_w = 0usize;
    let mut first_y = mh;
    let mut last_y = 0usize;
    for y in 0..mh {
        let row = &mask[y * mw..(y + 1) * mw];
        let mut best: Option<(usize, usize)> = None;
        let mut best_w = 0usize;
        let mut x = 0usize;
        while x < mw {
            if row[x] > 0 {
                let start = x;
                while x < mw && row[x] > 0 {
                    x += 1;
                }
                let end = x - 1;
                let sw = end - start + 1;
                if sw > best_w {
                    best_w = sw;
                    best = Some((start, end));
                }
            } else {
                x += 1;
            }
        }
        if let Some((lx, rx)) = best {
            let sw = rx - lx + 1;
            max_span_w = max_span_w.max(sw);
            first_y = first_y.min(y);
            last_y = last_y.max(y);
            spans.push(Some((lx, rx)));
        } else {
            spans.push(None);
        }
    }
    if max_span_w < 44 || last_y <= first_y + 24 {
        return None;
    }

    // Only activate contour wrapping on genuinely curved/oval/jagged bubbles (top/bottom edges taper < 92% of max width)
    let span_h = last_y - first_y + 1;
    let edge_band = (span_h as f32 * 0.16).round().max(3.0) as usize;
    let top_sample_w = spans[first_y..(first_y + edge_band).min(mh)]
        .iter()
        .flatten()
        .map(|&(l, r)| r - l + 1)
        .max()
        .unwrap_or(max_span_w);
    let bot_sample_w = spans[last_y.saturating_sub(edge_band)..=last_y]
        .iter()
        .flatten()
        .map(|&(l, r)| r - l + 1)
        .max()
        .unwrap_or(max_span_w);
    if top_sample_w as f32 >= max_span_w as f32 * 0.92
        && bot_sample_w as f32 >= max_span_w as f32 * 0.92
    {
        return None;
    }

    let pad_x = (max_span_w as f32 * 0.075).clamp(8.0, 18.0);
    let pad_y = (span_h as f32 * 0.072).clamp(8.0, 18.0);
    let safe_y_min = first_y as f32 + pad_y;
    let safe_y_max = (last_y as f32 - pad_y).max(safe_y_min + 1.0);
    let usable_h = safe_y_max - safe_y_min;
    let rel_anchor_cy = anchor_cy - interior_bbox.y as f32;

    // Helper: compute TRUE contiguous horizontal intersection across ALL rows in vertical band [y1, y2]
    // so every single pixel of a rendered line (top, middle, and bottom) stays 100% inside the bubble mask!
    let band_chord = |y1: f32, y2: f32| -> Option<(f32, f32)> {
        let r1 = (y1.floor() as isize).clamp(0, (mh - 1) as isize) as usize;
        let r2 = (y2.ceil() as isize).clamp(r1 as isize, (mh - 1) as isize) as usize;
        let mut inter_l = 0usize;
        let mut inter_r = mw.saturating_sub(1);
        let mut rows_ok = 0usize;
        for y in r1..=r2 {
            let Some((lx, rx)) = spans[y] else {
                return None;
            };
            if rows_ok == 0 {
                inter_l = lx;
                inter_r = rx;
            } else {
                inter_l = inter_l.max(lx);
                inter_r = inter_r.min(rx);
            }
            if inter_r <= inter_l {
                return None;
            }
            rows_ok += 1;
        }
        if rows_ok == 0 {
            return None;
        }
        let safe_w = (inter_r - inter_l + 1) as f32 - pad_x * 2.0;
        if safe_w < 20.0 {
            return None;
        }
        let mean_cx = interior_bbox.x as f32 + (inter_l + inter_r) as f32 * 0.5;
        Some((safe_w, mean_cx))
    };

    let min_fs = min_font_size.max(8);
    let max_fs = max_font_size.max(min_fs);
    // Prefer shrinking a couple px over ugly mid-word hyphenation (`OLAH-RAGA`, `KE-NAPA`),
    // EXCEPT inside narrow vertical narration boxes where avoiding hyphenation would crush
    // words like `KUKATAKAN.` down to an unreadable 12px!
    let is_narrow_vertical = (span_h as f32) >= (max_span_w as f32) * 2.0 && max_span_w <= 135;
    let no_hyphen_floor = if is_narrow_vertical {
        min_fs.max(((max_fs as f32) * 0.72).round() as u32).min(max_fs)
    } else {
        min_fs.saturating_sub(4).max(12).min(min_fs)
    };
    let hyphen_max_fs = if is_narrow_vertical {
        (((max_span_w as f32 - pad_x * 2.0).max(40.0) / 4.8).round() as u32).clamp(min_fs, max_fs)
    } else {
        max_fs
    };

    for (allow_hyphenation, floor_fs, ceil_fs) in [
        (false, no_hyphen_floor, max_fs),
        (true, min_fs, hyphen_max_fs),
    ] {
        for fs in (floor_fs..=ceil_fs).rev() {
            let scale = PxScale::from(fs as f32);
            let scaled = font.as_scaled(scale);
            let line_h = (scaled.ascent() - scaled.descent()).max(fs as f32 * 0.92);
            let spacing = (fs as f32 * line_spacing_ratio).round().max(1.0);
            let step = line_h + spacing;
            let max_k = (((usable_h + spacing) / step).floor() as usize).clamp(1, 12);

            for k in 1..=max_k {
                let total_h = line_h * k as f32 + spacing * (k.saturating_sub(1)) as f32;
                if total_h > usable_h + 1.0 {
                    break;
                }
                let max_top = (safe_y_max - total_h).max(safe_y_min);
                let top_y = (rel_anchor_cy - total_h * 0.5).clamp(safe_y_min, max_top);

                let mut band_widths = Vec::with_capacity(k);
                let mut band_centers = Vec::with_capacity(k);
                let mut bands_ok = true;
                for i in 0..k {
                    let y1 = top_y + i as f32 * step;
                    let y2 = y1 + line_h;
                    let Some((bw, cx)) = band_chord(y1, y2) else {
                        bands_ok = false;
                        break;
                    };
                    if bw < (fs as f32 * 1.4).max(20.0) {
                        bands_ok = false;
                        break;
                    }
                    band_widths.push(bw);
                    band_centers.push(cx);
                }
                if !bands_ok {
                    continue;
                }

                if let Some(lines) =
                    wrap_text_to_line_widths(font, scale, text, &band_widths, allow_hyphenation)
                {
                    if lines.len() != k {
                        // Smaller `k` was already tried; keep exact-k fit for symmetric vertical centering
                        continue;
                    }
                    let max_w = lines
                        .iter()
                        .map(|l| measure_line_width(font, scale, l))
                        .fold(0.0f32, f32::max);
                    return Some(FittedTextLayout {
                        font_size: fs,
                        lines,
                        line_height: line_h,
                        line_spacing: spacing,
                        total_height: total_h,
                        max_line_width: max_w,
                        line_centers_x: Some(band_centers),
                    });
                }
            }
        }
    }
    None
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
    let is_narrow_vertical = avail_h >= avail_w * 2.0 && avail_w <= 130.0;
    let no_hyphen_floor = if is_narrow_vertical {
        min_fs.max(((max_fs as f32) * 0.72).round() as u32).min(max_fs)
    } else {
        min_fs.saturating_sub(4).max(12).min(min_fs)
    };
    let hyphen_max_fs = if is_narrow_vertical {
        ((avail_w / 4.8).round() as u32).clamp(min_fs, max_fs)
    } else {
        max_fs
    };

    for (allow_hyphenation, floor_fs, ceil_fs) in [
        (false, no_hyphen_floor, max_fs),
        (true, min_fs, hyphen_max_fs),
    ] {
        for fs in (floor_fs..=ceil_fs).rev() {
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
                    line_centers_x: None,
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

    #[test]
    fn oval_bubble_contour_wraps_narrower_top_and_bottom_lines() {
        let font_path = std::path::Path::new("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        if !font_path.is_file() {
            return;
        }
        let font = FontArc::try_from_vec(std::fs::read(font_path).unwrap()).unwrap();
        let (mw, mh) = (180usize, 180usize);
        let mut mask = vec![0u8; mw * mh];
        let (rx, ry) = (86.0f32, 86.0f32);
        let (cx, cy) = (90.0f32, 90.0f32);
        for y in 0..mh {
            for x in 0..mw {
                let dx = (x as f32 - cx) / rx;
                let dy = (y as f32 - cy) / ry;
                if dx * dx + dy * dy <= 1.0 {
                    mask[y * mw + x] = 255;
                }
            }
        }
        let bbox = BBox::new(100, 200, mw as i32, mh as i32);
        let text = "KARENA MEMBUNUHMU DENGAN TANGANKU SENDIRI ADALAH SATU-SATUNYA CARA!";
        let layout = fit_text_in_bubble_contour(&font, text, bbox, &mask, 290.0, 12, 22, 0.05)
            .expect("oval bubble should produce contour-aware layout");
        assert!(layout.lines.len() >= 3);
        assert_eq!(
            layout.line_centers_x.as_ref().map(|v| v.len()),
            Some(layout.lines.len())
        );
        let scale = PxScale::from(layout.font_size as f32);
        let first_w = measure_line_width(&font, scale, &layout.lines[0]);
        let mid_w = measure_line_width(&font, scale, &layout.lines[layout.lines.len() / 2]);
        assert!(
            first_w <= mid_w + 8.0,
            "oval contour top line ({first_w:.1}) should hug narrower top vs middle ({mid_w:.1}): {:?}",
            layout.lines
        );
    }

    #[test]
    fn rectangular_box_skips_oval_contour_wrapper() {
        let font_path = std::path::Path::new("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        if !font_path.is_file() {
            return;
        }
        let font = FontArc::try_from_vec(std::fs::read(font_path).unwrap()).unwrap();
        let mask = vec![255u8; 200 * 100];
        let bbox = BBox::new(0, 0, 200, 100);
        let res = fit_text_in_bubble_contour(&font, "KOTAK NARASI PERSEGI", bbox, &mask, 50.0, 12, 24, 0.05);
        assert!(res.is_none(), "flat rectangular caption box should use standard rectangular wrap");
    }

    #[test]
    fn narrow_vertical_box_stays_legible_instead_of_shrinking_to_12px() {
        let font_path = std::path::Path::new("../../assets/fonts/wildwords/CC Wild Words Roman.ttf");
        if !font_path.is_file() {
            return;
        }
        let font = FontArc::try_from_vec(std::fs::read(font_path).unwrap()).unwrap();
        // Reproduces My Experience ch.1 strip 003 narrow vertical box (88x362) with `SUDAH KUKATAKAN.`
        let layout = fit_text_in_box(&font, "SUDAH KUKATAKAN.", 88.0, 362.0, 16, 28, 0.05)
            .expect("narrow vertical box must fit text");
        assert!(
            layout.font_size >= 18,
            "narrow vertical box must NOT shrink to tiny 12px just to avoid hyphenation, got {}px ({:?})",
            layout.font_size,
            layout.lines
        );
    }
}
