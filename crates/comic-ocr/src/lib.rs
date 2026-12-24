pub mod ctd;
pub mod engine;
pub mod grouping;
pub mod tiling;

pub use ctd::{CtdConfig, CtdTileOutput};
pub use engine::{OcrDetectorMode, OcrEngine, OcrEngineConfig, OcrLanguage};
pub use grouping::{GroupingConfig, group_ocr_regions, group_ocr_regions_with_image};
pub use tiling::{deduplicate_regions, retry_better, tile_ranges};
