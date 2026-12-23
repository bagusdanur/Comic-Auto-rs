use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Pixel bounding box matching production JSON schema (`{x, y, width, height}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BBox {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl BBox {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x: x.max(0),
            y: y.max(0),
            width: width.max(0),
            height: height.max(0),
        }
    }

    pub fn right(&self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height
    }

    pub fn area(&self) -> i64 {
        (self.width.max(0) as i64) * (self.height.max(0) as i64)
    }

    pub fn center_x(&self) -> f64 {
        self.x as f64 + self.width as f64 / 2.0
    }

    pub fn center_y(&self) -> f64 {
        self.y as f64 + self.height as f64 / 2.0
    }

    pub fn clamp(&self, img_w: u32, img_h: u32) -> Self {
        let max_w = img_w as i32;
        let max_h = img_h as i32;
        let x1 = self.x.clamp(0, max_w);
        let y1 = self.y.clamp(0, max_h);
        let x2 = self.right().clamp(x1, max_w);
        let y2 = self.bottom().clamp(y1, max_h);
        Self {
            x: x1,
            y: y1,
            width: x2 - x1,
            height: y2 - y1,
        }
    }

    pub fn expand(&self, pad_x: i32, pad_y: i32, img_w: u32, img_h: u32) -> Self {
        Self {
            x: self.x - pad_x,
            y: self.y - pad_y,
            width: self.width + pad_x * 2,
            height: self.height + pad_y * 2,
        }
        .clamp(img_w, img_h)
    }

    pub fn union(&self, other: &BBox) -> BBox {
        let x1 = self.x.min(other.x);
        let y1 = self.y.min(other.y);
        let x2 = self.right().max(other.right());
        let y2 = self.bottom().max(other.bottom());
        BBox {
            x: x1,
            y: y1,
            width: (x2 - x1).max(0),
            height: (y2 - y1).max(0),
        }
    }

    pub fn intersection_area(&self, other: &BBox) -> i64 {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 <= x1 || y2 <= y1 {
            0
        } else {
            (x2 - x1) as i64 * (y2 - y1) as i64
        }
    }

    pub fn iou(&self, other: &BBox) -> f64 {
        let inter = self.intersection_area(other);
        if inter <= 0 {
            return 0.0;
        }
        let denom = self.area() + other.area() - inter;
        if denom <= 0 {
            0.0
        } else {
            inter as f64 / denom as f64
        }
    }

    pub fn containment(&self, other: &BBox) -> f64 {
        let inter = self.intersection_area(other);
        let min_area = self.area().min(other.area());
        if min_area <= 0 {
            0.0
        } else {
            inter as f64 / min_area as f64
        }
    }
}

/// Raw OCR text line detection from `comic-ocr`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrRegion {
    pub id: String,
    pub text: String,
    pub confidence: f32,
    pub bbox: BBox,
    #[serde(default)]
    pub polygon: Vec<[i32; 2]>,
    #[serde(default)]
    pub angle_deg: f32,
    /// Optional neural dialogue-block index assigned by Comic Text Detector (`blk` head).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResult {
    pub width: u32,
    pub height: u32,
    pub region_count: usize,
    pub seconds: f64,
    pub peak_rss_mb: f64,
    pub backend: String,
    pub regions: Vec<OcrRegion>,
    /// Optional neural text-block bounding boxes detected by Comic Text Detector (`blk` head).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_blocks: Vec<BBox>,
}

/// Merged dialogue bubble/caption group ready for translation and typesetting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DialogueGroup {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub translation: String,
    pub bbox: BBox,
    pub region_ids: Vec<String>,
    #[serde(default)]
    pub region_bboxes: Vec<BBox>,
    #[serde(default)]
    pub confidence: f32,
    #[serde(default)]
    pub is_promo: bool,
    #[serde(default)]
    pub is_sfx: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationResult {
    pub provider: String,
    pub model: String,
    pub seconds: f64,
    pub groups: Vec<DialogueGroup>,
}

/// Surface classification per dialogue group (replaces `quality_pipeline_v2.py analyze`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceKind {
    FlatLightBubble,
    FlatDarkBubble,
    GradientBubble,
    OrnateFrame,
    Artwork,
    SourceCredit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SurfaceRegion {
    pub group_id: String,
    pub kind: SurfaceKind,
    pub fill_rgb: [u8; 3],
    pub is_dark: bool,
    pub is_enclosed: bool,
    pub safe_for_flat_fill: bool,
    pub eligible_for_lama: bool,
    pub interior_bbox: BBox,
    /// Optional binary interior mask packed row-major relative to `interior_bbox`.
    #[serde(skip)]
    pub interior_mask: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SurfaceMap {
    pub width: u32,
    pub height: u32,
    pub regions: Vec<SurfaceRegion>,
}

/// Outcome of text removal per group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovalGroupReport {
    pub id: String,
    pub status: String, // "CLEANED" | "PRESERVED" | "REMOVED_PROMO"
    pub method: String, // "flat_glyph_fill" | "dark_bubble_fill" | "lama_onnx" | "telea_fallback" | "preserved"
    #[serde(default)]
    pub reason: Option<String>,
    pub changed_pixels: usize,
    pub bbox: BBox,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovalReport {
    pub input_dimensions: [u32; 2],
    pub output_dimensions: [u32; 2],
    pub seconds: f64,
    pub changed_pixels: usize,
    pub allowed_mask_pixels: usize,
    pub outside_mask_changed_pixels: usize,
    pub lama_batches: usize,
    pub mode: String,
    pub results: Vec<RemovalGroupReport>,
}

/// Outcome of typesetting per group (`TYPESET`, `PRESERVED`, `NEEDS_REVIEW`, `REMOVED_PROMO`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypesetGroupReport {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
    pub bbox: BBox,
    pub font_size: u32,
    pub line_count: usize,
    pub text_color: [u8; 3],
    pub stroke_width: u32,
    pub stroke_fill: [u8; 3],
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub editor_alignment: String,
    #[serde(default)]
    pub editor_line_spacing: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypesetReport {
    pub input_dimensions: [u32; 2],
    pub output_dimensions: [u32; 2],
    pub seconds: f64,
    pub font: String,
    pub changed_pixels: usize,
    pub outside_typeset_box_changed_pixels: usize,
    pub results: Vec<TypesetGroupReport>,
}

/// Quality V2 validation output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityReport {
    pub status: String, // "PASS" | "REVIEW"
    pub review_reasons: Vec<String>,
    pub dimensions_match: bool,
    pub outside_mask_changed_pixels: usize,
    pub preserved_count: usize,
    pub unfit_count: usize,
    pub typeset_count: usize,
}

/// Pipeline status written per page to `metadata/page-NNN/pipeline-status.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStatus {
    pub status: String,
    pub stage: String,
    pub input: String,
    pub output: String,
    pub job_dir: String,
    pub durations: HashMap<String, f64>,
    pub seconds: f64,
    pub dimensions: [u32; 2],
    pub ocr_regions: usize,
    pub translated_groups: usize,
    pub review_ids: Vec<String>,
    pub peak_rss_mb: f64,
    pub pipeline_engine: String,
    pub layout_engine: String,
    pub hybrid_mode: String,
    #[serde(default)]
    pub passthrough: bool,
    #[serde(default)]
    pub passthrough_reason: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Database row models matching production SQLite tables 1:1.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComicRow {
    pub id: String,
    pub title: String,
    pub slug: String,
    pub category: String,
    pub created_at: f64,
    pub updated_at: f64,
    #[serde(default)]
    pub chapter_count: i64,
    #[serde(default)]
    pub job_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterRow {
    pub id: String,
    pub comic_id: String,
    pub number: String,
    pub slug: String,
    pub created_at: f64,
    pub updated_at: f64,
    #[serde(default)]
    pub job_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRow {
    pub id: String,
    pub status: String,
    pub input_path: String,
    pub output_path: String,
    pub requested_output_path: Option<String>,
    pub options: Value,
    pub stage: String,
    pub progress: f64,
    pub review_count: i64,
    pub error: Option<String>,
    pub queue_position: Option<f64>,
    pub created_at: f64,
    pub updated_at: f64,
    pub started_at: Option<f64>,
    pub completed_at: Option<f64>,
    pub heartbeat_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_pages: Option<Vec<ReviewPageSummary>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPageSummary {
    pub page: i64,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRow {
    pub id: String,
    pub job_id: String,
    pub filename: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub status: String,
    pub output_path: Option<String>,
    pub metadata_path: Option<String>,
    pub region_count: i64,
    pub crop_top: i64,
    pub crop_bottom: i64,
    pub crop_updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionRow {
    pub id: String,
    pub image_id: String,
    pub source_text: Option<String>,
    pub translation: Option<String>,
    pub bbox: BBox,
    pub status: String,
    pub metadata: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingRow {
    pub key: String,
    pub value: String,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryJobRow {
    pub id: String,
    pub comic_id: String,
    pub chapter_number: String,
    pub status: String,
    pub stage: String,
    pub progress: f64,
    pub raw_zip_path: String,
    pub translated_zip_path: String,
    pub work_path: String,
    pub proposal: Option<Value>,
    pub error: Option<String>,
    pub created_at: f64,
    pub updated_at: f64,
    pub started_at: Option<f64>,
    pub completed_at: Option<f64>,
    pub heartbeat_at: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryReferenceRow {
    pub id: String,
    pub comic_id: String,
    pub memory_job_id: Option<String>,
    pub chapter_number: String,
    pub summary: Value,
    pub created_at: f64,
}

/// Convert arbitrary title/chapter strings into safe folder slugs matching `server.ts`.
pub fn folder_slug(value: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_dash = true;
    for ch in value.chars() {
        let lc = ch.to_ascii_lowercase();
        if lc.is_ascii_alphanumeric() {
            out.push(lc);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn now_unix_f64() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
