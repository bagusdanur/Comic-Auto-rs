use comic_core::{BBox, DialogueGroup};
use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops::{self, FilterType}};
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const DEFAULT_VISION_MODEL: &str = "cbai/glm-5.3-flash";

#[derive(Debug, Clone)]
pub struct VisionSceneCrop {
    pub data_uri: String,
    /// `(tag_number, group_id, source_text, is_kinship_target)`
    pub items: Vec<(usize, String, String, bool)>,
}

/// Detect whether `text` contains kinship / seniority / addressing words where visual speaker
/// cues (who is older/younger, bubble tails, gender) prevent Kakak/Adik swaps.
pub fn has_kinship_trigger(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:brothers?|sisters?|bros?|sis|siblings?|hyung|oppa|noona|unnie|unni|orabeoni|dongsaeng|onii(?:-?(?:san|chan|sama))?|onee(?:-?(?:san|chan|sama))?|aniki|otouto|imouto|gege|jiejie|didi|meimei|kakak|adik|sunbae|hoobae|senpai|kouhai)\b|형님|형아|오빠|누나|누님|언니|동생|선배|후배|어머니|아버지|형(?:[\s,!?.]|$)|お兄|兄貴|兄さん|兄ちゃん|お姉|姉貴|姉さん|姉ちゃん|先輩|後輩|弟|妹|哥哥|大哥|姐姐|大姐|弟弟|妹妹|师兄|师姐|师弟|师妹|師兄|師姐|前辈|后辈)",
        )
        .unwrap()
    });
    re.is_match(text)
}

/// Return indices of non-promo dialogue groups containing kinship triggers.
pub fn find_kinship_group_indices(groups: &[DialogueGroup]) -> Vec<usize> {
    groups
        .iter()
        .enumerate()
        .filter(|(_, g)| !g.is_promo && !g.text.trim().is_empty() && has_kinship_trigger(&g.text))
        .map(|(i, _)| i)
        .collect()
}

/// Build up to `max_crops` lightweight annotated JPEG scene crops (max 720px wide) around
/// kinship dialogue bubbles so a Vision LLM can inspect character ages and bubble tails.
pub fn build_kinship_scene_crops(
    img: &RgbImage,
    groups: &[DialogueGroup],
    max_crops: usize,
) -> Vec<VisionSceneCrop> {
    let triggered = find_kinship_group_indices(groups);
    if triggered.is_empty() {
        return Vec::new();
    }

    let (w, h) = img.dimensions();
    if w < 64 || h < 64 {
        return Vec::new();
    }

    // Group triggered bubbles into vertical scene bands (span <= 950px)
    let mut bands: Vec<(i32, i32, Vec<usize>)> = Vec::new();
    for idx in triggered {
        let b = groups[idx].bbox;
        if let Some(last) = bands.last_mut() {
            let new_top = last.0.min(b.y);
            let new_bot = last.1.max(b.bottom());
            if new_bot - new_top <= 950 {
                last.0 = new_top;
                last.1 = new_bot;
                last.2.push(idx);
                continue;
            }
        }
        bands.push((b.y, b.bottom(), vec![idx]));
    }

    let mut crops = Vec::new();
    for (min_y, max_y, trig_indices) in bands.into_iter().take(max_crops.max(1)) {
        let crop_y1 = (min_y - 260).max(0) as u32;
        let crop_y2 = (max_y + 260).min(h as i32) as u32;
        if crop_y2 <= crop_y1 + 32 {
            continue;
        }
        let crop_h = crop_y2 - crop_y1;
        let mut slice = imageops::crop_imm(img, 0, crop_y1, w, crop_h).to_image();

        // Collect all non-promo bubbles overlapping this scene slice for speaker alternation context
        let mut items = Vec::new();
        let mut tag = 1usize;
        for (gi, g) in groups.iter().enumerate() {
            if g.is_promo || g.text.trim().is_empty() {
                continue;
            }
            if g.bbox.bottom() < crop_y1 as i32 || g.bbox.y > crop_y2 as i32 {
                continue;
            }
            let is_target = trig_indices.contains(&gi);
            let local_box = BBox::new(
                g.bbox.x,
                g.bbox.y - crop_y1 as i32,
                g.bbox.width,
                g.bbox.height,
            )
            .clamp(w, crop_h);
            let color = if is_target {
                Rgb([230, 52, 60])
            } else {
                Rgb([56, 168, 240])
            };
            draw_box_outline(&mut slice, local_box, color, 3);
            draw_tag_badge(&mut slice, local_box.x as u32, local_box.y as u32, tag, color);
            items.push((tag, g.id.clone(), g.text.clone(), is_target));
            tag += 1;
            if tag > 9 {
                break;
            }
        }

        if items.is_empty() {
            continue;
        }

        // Resize to lightweight thumbnail (max width 720px, max height 1280px)
        let scale = (720.0 / w as f32).min(1280.0 / crop_h as f32).min(1.0);
        let resized = if scale < 0.99 {
            let nw = ((w as f32 * scale).round() as u32).max(64);
            let nh = ((crop_h as f32 * scale).round() as u32).max(64);
            imageops::resize(&slice, nw, nh, FilterType::Triangle)
        } else {
            slice
        };

        let mut jpeg_buf = Vec::new();
        if JpegEncoder::new_with_quality(&mut jpeg_buf, 76)
            .encode_image(&resized)
            .is_ok()
        {
            let data_uri = format!("data:image/jpeg;base64,{}", base64_encode(&jpeg_buf));
            crops.push(VisionSceneCrop { data_uri, items });
        }
    }

    crops
}

/// Parse vision speaker-hint JSON into `bubble_id -> concise context line`.
pub fn parse_vision_hints_json(raw: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let trimmed = raw.trim();
    let candidate = if let Some(start) = trimmed.find('{') {
        if let Some(end) = trimmed.rfind('}') {
            &trimmed[start..=end]
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    let Ok(val) = serde_json::from_str::<serde_json::Value>(candidate) else {
        return out;
    };
    let Some(arr) = val.get("hints").and_then(|v| v.as_array()) else {
        return out;
    };
    for item in arr {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        if id.is_empty() {
            continue;
        }
        let speaker = item.get("speaker").and_then(|v| v.as_str()).unwrap_or("").trim();
        let listener = item.get("listener").and_then(|v| v.as_str()).unwrap_or("").trim();
        let note = item
            .get("kinship_note")
            .or_else(|| item.get("note"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let mut parts = Vec::new();
        if !speaker.is_empty() {
            parts.push(format!("speaker={speaker}"));
        }
        if !listener.is_empty() {
            parts.push(format!("listener={listener}"));
        }
        if !note.is_empty() {
            parts.push(note.to_string());
        }
        if !parts.is_empty() {
            out.insert(id.to_string(), parts.join(" | "));
        }
    }
    out
}

fn draw_box_outline(img: &mut RgbImage, b: BBox, color: Rgb<u8>, thickness: i32) {
    let (w, h) = img.dimensions();
    let x1 = b.x.max(0);
    let y1 = b.y.max(0);
    let x2 = b.right().min(w as i32);
    let y2 = b.bottom().min(h as i32);
    for t in 0..thickness {
        for x in x1..x2 {
            if y1 + t < y2 {
                img.put_pixel(x as u32, (y1 + t) as u32, color);
            }
            if y2 - 1 - t >= y1 {
                img.put_pixel(x as u32, (y2 - 1 - t) as u32, color);
            }
        }
        for y in y1..y2 {
            if x1 + t < x2 {
                img.put_pixel((x1 + t) as u32, y as u32, color);
            }
            if x2 - 1 - t >= x1 {
                img.put_pixel((x2 - 1 - t) as u32, y as u32, color);
            }
        }
    }
}

/// Draw a tiny high-contrast solid badge + 3x5 bitmap digit (`1`..`9`) at `(ox, oy)`.
fn draw_tag_badge(img: &mut RgbImage, ox: u32, oy: u32, num: usize, bg: Rgb<u8>) {
    let (w, h) = img.dimensions();
    let bw = 22u32;
    let bh = 22u32;
    let bx = ox.min(w.saturating_sub(bw));
    let by = oy.saturating_sub(bh).min(h.saturating_sub(bh));
    for y in by..(by + bh).min(h) {
        for x in bx..(bx + bw).min(w) {
            img.put_pixel(x, y, bg);
        }
    }
    const DIGITS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111], // 0
        [0b010, 0b110, 0b010, 0b010, 0b111], // 1
        [0b111, 0b001, 0b111, 0b100, 0b111], // 2
        [0b111, 0b001, 0b111, 0b001, 0b111], // 3
        [0b101, 0b101, 0b111, 0b001, 0b001], // 4
        [0b111, 0b100, 0b111, 0b001, 0b111], // 5
        [0b111, 0b100, 0b111, 0b101, 0b111], // 6
        [0b111, 0b001, 0b010, 0b010, 0b010], // 7
        [0b111, 0b101, 0b111, 0b101, 0b111], // 8
        [0b111, 0b101, 0b111, 0b001, 0b111], // 9
    ];
    let d = DIGITS[num % 10];
    let sx = bx + 6;
    let sy = by + 4;
    for (ry, row) in d.iter().enumerate() {
        for rx in 0..3 {
            if (row >> (2 - rx)) & 1 == 1 {
                for dy in 0..3 {
                    for dx in 0..3 {
                        let px = sx + rx * 3 + dx;
                        let py = sy + (ry as u32) * 3 + dy;
                        if px < w && py < h {
                            img.put_pixel(px, py, Rgb([255, 255, 255]));
                        }
                    }
                }
            }
        }
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_only_on_kinship_terms_and_builds_valid_jpeg_crop() {
        assert!(has_kinship_trigger("Brother, wait for me!"));
        assert!(has_kinship_trigger("Unnie, look at this photo"));
        assert!(has_kinship_trigger("Did hyung really say that?"));
        assert!(!has_kinship_trigger("Let's go eat ramen together!"));

        let img = RgbImage::from_pixel(800, 1600, Rgb([240, 240, 245]));
        let groups = vec![
            DialogueGroup {
                id: "bubble-001".into(),
                text: "Hello there".into(),
                translation: String::new(),
                bbox: BBox::new(100, 100, 180, 60),
                region_ids: vec![],
                region_bboxes: vec![],
                confidence: 0.98,
                is_promo: false,
                is_sfx: false,
            },
            DialogueGroup {
                id: "bubble-002".into(),
                text: "Brother, stop!".into(),
                translation: String::new(),
                bbox: BBox::new(420, 820, 200, 70),
                region_ids: vec![],
                region_bboxes: vec![],
                confidence: 0.99,
                is_promo: false,
                is_sfx: false,
            },
        ];
        let crops = build_kinship_scene_crops(&img, &groups, 2);
        assert_eq!(crops.len(), 1);
        assert!(crops[0].data_uri.starts_with("data:image/jpeg;base64,"));
        assert!(crops[0].items.iter().any(|(_, id, _, is_t)| id == "bubble-002" && *is_t));
    }

    #[test]
    fn parses_vision_hints_json_with_fences() {
        let raw = "```json\n{\"hints\":[{\"id\":\"bubble-002\",\"speaker\":\"younger sister\",\"listener\":\"older brother\",\"kinship_note\":\"Translate Brother as Kakak/Kak\"}]}\n```";
        let map = parse_vision_hints_json(raw);
        assert_eq!(map.len(), 1);
        assert!(map["bubble-002"].contains("Kakak/Kak"));
    }
}
