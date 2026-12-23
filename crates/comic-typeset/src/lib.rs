pub mod color;
pub mod engine;
pub mod layout;

pub use color::{TextStyleColors, extract_source_colors};
pub use engine::{FontStyle, SingleRegionRenderParams, TypesetConfig, TypesetEngine};
pub use layout::{
    TextAlign, fit_text_in_box, fit_text_in_bubble_contour, sanitize_text_for_font,
    vertical_band_center,
};
