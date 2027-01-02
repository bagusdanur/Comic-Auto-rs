pub mod credits;
pub mod export;
pub mod logo_stamp;
pub mod template;

pub use credits::{
    BrandingReplaceReport, CreditCardBands, PillInpaintFn, append_ryukomik_outro_banner,
    apply_full_page_branding, apply_full_page_branding_with_inpaint, confirmed_credit,
    crop_and_splice_image, detect_credit_card_bands, erase_scanlator_pills, is_promo_only_page,
    map_y_after_crop_and_splice, replace_scanlator_branding,
    replace_scanlator_branding_with_inpaint,
};
pub use export::{
    PageCrop, build_chapter_webp_archive, export_single_page_download, render_preview_jpeg,
    validate_quality_v2,
};
pub use logo_stamp::{LogoStampConfig, stamp_logo_in_memory, stamp_logo_on_file};
pub use template::{
    TemplateMatchKind, VisualLogoMatch, VisualLogoTemplate, detect_visual_logos,
    load_logo_templates,
};
