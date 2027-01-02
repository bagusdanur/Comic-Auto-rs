use anyhow::{Context, Result, anyhow};
use comic_branding::{
    LogoStampConfig, PageCrop, apply_full_page_branding_with_inpaint, build_chapter_webp_archive,
    crop_and_splice_image, detect_credit_card_bands, is_promo_only_page,
    map_y_after_crop_and_splice, validate_quality_v2,
};
use comic_clean::{CleanEngine, CleanEngineConfig, InpaintBackend, analyze_surfaces};
use comic_core::{
    AppConfig, Database, DialogueGroup, JobRow, PipelineStatus,
    raw_join::prepare_joined_inputs,
    resource::SystemSnapshot,
};
use comic_ocr::{GroupingConfig, OcrDetectorMode, OcrEngine, OcrEngineConfig, OcrLanguage};
use comic_translate::{ChapterContext, ComicMemory, ProviderKind, TranslationClient};
use comic_typeset::{TypesetConfig, TypesetEngine};
use image::{RgbImage, imageops};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::info;

pub const SUPPORTED_INPUT_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "avif"];

struct PrefetchedPage {
    source_img: RgbImage,
    ocr_result: comic_core::OcrResult,
    neural_text_mask: Option<image::GrayImage>,
    ocr_seconds: f64,
    detected_lang: OcrLanguage,
}

struct TranslatedPageWork {
    input_path: PathBuf,
    output_path: PathBuf,
    page_meta_dir: PathBuf,
    source_img: RgbImage,
    ocr_result: comic_core::OcrResult,
    neural_text_mask: Option<image::GrayImage>,
    ocr_seconds: f64,
    groups: Vec<DialogueGroup>,
    surface_map: Option<comic_core::SurfaceMap>,
    durations: HashMap<String, f64>,
    total_started: Instant,
    stamp_logo: bool,
    passthrough: bool,
}

struct PendingRender {
    out_filename: String,
    out_png: PathBuf,
    page_meta: PathBuf,
    handle: tokio::task::JoinHandle<
        Result<(PipelineStatus, Vec<DialogueGroup>, Vec<comic_core::TypesetGroupReport>)>,
    >,
}

pub struct PipelineRuntime {
    pub cfg: AppConfig,
    pub db: Database,
    pub ocr: OcrEngine,
    pub clean: CleanEngine,
    pub typeset: TypesetEngine,
    pub translator: TranslationClient,
    pub downloader: crate::downloader::DownloaderState,
}

impl PipelineRuntime {
    pub fn build(cfg: AppConfig) -> Result<Arc<Self>> {
        let db = Database::new(&cfg.db_path);
        db.init()?;

        let saved_detector_mode = db
            .get_setting("ocr_detector_mode", &cfg.ocr_detector_mode)
            .unwrap_or_else(|_| cfg.ocr_detector_mode.clone());
        let saved_inpaint_backend = db
            .get_setting("inpaint_backend", &cfg.inpaint_backend)
            .unwrap_or_else(|_| cfg.inpaint_backend.clone());

        let ocr = OcrEngine::new(OcrEngineConfig {
            det_model_path: cfg.ocr_det_model.clone(),
            rec_model_path: cfg.ocr_rec_model.clone(),
            dict_path: cfg.ocr_dict_path.clone(),
            ko_rec_model_path: Some(cfg.root_dir.join("models/ocr/ko/rec.onnx")),
            ko_dict_path: Some(cfg.root_dir.join("models/ocr/ko/dict.txt")),
            cls_model_path: cfg.ocr_cls_model.clone(),
            ctd_model_path: cfg.ctd_model.clone(),
            detector_mode: OcrDetectorMode::from_str_lossy(&saved_detector_mode),
            intra_threads: cfg.onnx_threads,
            tile_height: cfg.tile_height,
            tile_overlap: cfg.tile_overlap,
            retry_confidence_below: cfg.ocr_retry_confidence_below,
            idle_unload_after: Duration::from_secs(cfg.model_idle_unload_secs),
            ..Default::default()
        });

        let clean = CleanEngine::new(CleanEngineConfig {
            lama_model_path: cfg.lama_model.clone(),
            migan_model_path: cfg.migan_model.clone(),
            preferred_backend: InpaintBackend::from_str_lossy(&saved_inpaint_backend),
            intra_threads: cfg.onnx_threads,
            idle_unload_after: Duration::from_secs(cfg.model_idle_unload_secs),
            strict_artwork_inpaint: true,
            ..Default::default()
        });

        let typeset = TypesetEngine::load(TypesetConfig {
            font_roman: cfg.typeset_font.clone(),
            font_italic: cfg.typeset_font_italic.clone(),
            font_bold_italic: cfg.typeset_font_bold_italic.clone(),
            min_font_size: cfg.typeset_min_font_size,
            max_font_size: cfg.typeset_max_font_size,
            min_scale_ratio: cfg.typeset_min_scale_ratio,
            ..Default::default()
        })?;

        let translator = TranslationClient::new(cfg.clone())?;
        let downloader = crate::downloader::DownloaderState::new()?;

        Ok(Arc::new(Self {
            cfg,
            db,
            ocr,
            clean,
            typeset,
            translator,
            downloader,
        }))
    }

    pub fn unload_idle_models(&self) {
        self.ocr.unload_if_idle();
        self.clean.unload_if_idle();
    }

    /// Resolve RAW source language with priority:
    /// `job.options.source_language` -> `settings["comic_raw_lang:<comic_id>"]` -> `settings["default_raw_language"]` -> `Auto`.
    fn resolve_job_source_language(&self, job: &JobRow) -> OcrLanguage {
        if let Some(raw) = job
            .options
            .get("source_language")
            .or_else(|| job.options.get("raw_language"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            return OcrLanguage::from_str_lossy(raw);
        }
        if let Some(cid) = job
            .options
            .get("comic_id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let book_lang = self
                .db
                .get_setting(&format!("comic_raw_lang:{cid}"), "")
                .unwrap_or_default();
            let trimmed = book_lang.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
                return OcrLanguage::from_str_lossy(trimmed);
            }
        }
        let default_lang = self
            .db
            .get_setting("default_raw_language", "auto")
            .unwrap_or_else(|_| "auto".into());
        OcrLanguage::from_str_lossy(&default_lang)
    }

    /// Decode source image and run in-process ONNX OCR (safe to run inside `spawn_blocking`
    /// while the previous page awaits network-bound LLM translation).
    fn decode_and_ocr_page(&self, input_path: &Path, source_lang: OcrLanguage) -> Result<PrefetchedPage> {
        let meta_stat = std::fs::metadata(input_path)
            .with_context(|| format!("missing input image {}", input_path.display()))?;
        if meta_stat.len() == 0 {
            return Err(anyhow!("INPUT_FILE_EMPTY: input image has zero bytes"));
        }
        let source_img = image::open(input_path)
            .with_context(|| format!("failed to decode {}", input_path.display()))?
            .to_rgb8();
        let det_mode = self
            .db
            .get_setting("ocr_detector_mode", &self.cfg.ocr_detector_mode)
            .unwrap_or_else(|_| self.cfg.ocr_detector_mode.clone());
        self.ocr
            .set_detector_mode(OcrDetectorMode::from_str_lossy(&det_mode));
        let t0 = Instant::now();
        let (ocr_result, neural_text_mask, detected_lang) = self
            .ocr
            .recognize_page_with_auto_lang(&source_img, source_lang)?;
        let ocr_seconds = round2(t0.elapsed().as_secs_f64());
        Ok(PrefetchedPage {
            source_img,
            ocr_result,
            neural_text_mask,
            ocr_seconds,
            detected_lang,
        })
    }

    /// Run the complete single-page pipeline in-memory (zero subprocesses, zero redundant PNG I/O).
    #[allow(clippy::too_many_arguments)]
    pub async fn process_single_page(
        &self,
        input_path: &Path,
        output_path: &Path,
        page_meta_dir: &Path,
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_override: Option<&[String]>,
        memory: &ComicMemory,
        glossary: &HashMap<String, String>,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
        min_y: i32,
        stamp_logo: bool,
        source_lang: OcrLanguage,
    ) -> Result<(PipelineStatus, Vec<DialogueGroup>, Vec<comic_core::TypesetGroupReport>)> {
        let prefetched = self.decode_and_ocr_page(input_path, source_lang)?;
        self.process_prefetched_page(
            input_path,
            output_path,
            page_meta_dir,
            prefetched,
            provider,
            model_override,
            fallback_override,
            memory,
            glossary,
            chapter_context,
            chapter_label,
            min_y,
            stamp_logo,
            source_lang,
        )
        .await
    }

    /// Stage 2–3: Grouping, credit-band promo filtering, Vision speaker context & sequential LLM translation.
    /// Produces a self-contained `TranslatedPageWork` ready to be rendered on a background CPU thread
    /// while the next page immediately begins its network-bound LLM translation.
    #[allow(clippy::too_many_arguments)]
    async fn translate_prefetched_page(
        &self,
        input_path: &Path,
        output_path: &Path,
        page_meta_dir: &Path,
        prefetched: PrefetchedPage,
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_override: Option<&[String]>,
        memory: &ComicMemory,
        glossary: &HashMap<String, String>,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
        min_y: i32,
        stamp_logo: bool,
        source_lang: OcrLanguage,
    ) -> Result<TranslatedPageWork> {
        let total_started = Instant::now();
        std::fs::create_dir_all(page_meta_dir)?;
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let PrefetchedPage {
            source_img,
            ocr_result,
            neural_text_mask,
            ocr_seconds,
            detected_lang,
        } = prefetched;
        let effective_lang = if source_lang == OcrLanguage::Auto {
            detected_lang
        } else {
            source_lang
        };
        let inpaint_pref = self
            .db
            .get_setting("inpaint_backend", &self.cfg.inpaint_backend)
            .unwrap_or_else(|_| self.cfg.inpaint_backend.clone());
        self.clean
            .set_preferred_backend(InpaintBackend::from_str_lossy(&inpaint_pref));
        let mut durations = HashMap::new();
        durations.insert("OCR".into(), ocr_seconds);
        std::fs::write(
            page_meta_dir.join("ocr-result.json"),
            serde_json::to_string_pretty(&ocr_result)?,
        )?;

        // Stage 2: Image-aware reading-order grouping (blocks merges across dark panel/bubble borders)
        let mut groups = comic_ocr::group_ocr_regions_with_image(
            &ocr_result.regions,
            &source_img,
            &GroupingConfig {
                min_confidence: (self.cfg.ocr_confidence_threshold - 0.15).max(0.45),
                min_y,
                rtl_reading_order: effective_lang.is_rtl(),
                vertical_text_mode: effective_lang.supports_vertical(),
                ..Default::default()
            },
        );

        // Mark any group falling inside a detected full-width raw intro/outro credit card
        // (or publisher credit strip above the outro) as promo so we never waste LLM calls
        // translating scanlator warning/credit banners that will be cropped/replaced.
        let credit_bands = detect_credit_card_bands(&source_img, &ocr_result);
        for g in &mut groups {
            let gy = g.bbox.y.max(0) as u32;
            let gb = g.bbox.bottom().max(0) as u32;
            if credit_bands.intro_bottom_y.is_some_and(|y_end| gb <= y_end)
                || credit_bands.outro_top_y.is_some_and(|y_start| gy >= y_start)
                || credit_bands
                    .pre_outro_wipe
                    .is_some_and(|(w1, w2)| gy >= w1 && gb <= w2)
                || credit_bands
                    .mid_promo_banners
                    .iter()
                    .any(|&(b1, b2)| gb > b1 && gy < b2)
            {
                g.is_promo = true;
            }
        }

        let has_dialogue = groups.iter().any(|g| !g.is_promo);
        if !has_dialogue {
            return Ok(TranslatedPageWork {
                input_path: input_path.to_path_buf(),
                output_path: output_path.to_path_buf(),
                page_meta_dir: page_meta_dir.to_path_buf(),
                source_img,
                ocr_result,
                neural_text_mask,
                ocr_seconds,
                groups,
                surface_map: None,
                durations,
                total_started,
                stamp_logo,
                passthrough: true,
            });
        }

        // Stage 2.5: Surface Analysis V2 (in-memory, ~0.02s) — run BEFORE translation so we know
        // which regions sit inside enclosed speech bubbles vs floating on background artwork/UI,
        // preventing over-translation of tiny street signs, packaging, phone UI, & decorative SFX!
        let t0 = Instant::now();
        let surface_map = analyze_surfaces(&source_img, &groups);
        durations.insert("SURFACE_ANALYSIS_V2".into(), round2(t0.elapsed().as_secs_f64()));
        std::fs::write(
            page_meta_dir.join("surface-map.json"),
            serde_json::to_string_pretty(&surface_map)?,
        )?;
        let enclosed_hints: HashMap<String, bool> = surface_map
            .regions
            .iter()
            .map(|r| (r.group_id.clone(), r.is_enclosed))
            .collect();

        // Stage 3: Lightweight Vision Speaker Context (only when page has Kakak/Adik kinship terms) + Async LLM Translation
        let vision_enabled = self
            .db
            .get_setting("vision_context_enabled", "true")
            .unwrap_or_else(|_| "true".into())
            .trim()
            .eq_ignore_ascii_case("true");
        let polish_enabled = self
            .db
            .get_setting("translation_polish_enabled", "true")
            .unwrap_or_else(|_| "true".into())
            .trim()
            .eq_ignore_ascii_case("true");
        let vision_model = self
            .db
            .get_setting("vision_model", comic_translate::DEFAULT_VISION_MODEL)
            .unwrap_or_else(|_| comic_translate::DEFAULT_VISION_MODEL.into());
        let vision_hints = if vision_enabled {
            let tv = Instant::now();
            let hints = self
                .translator
                .analyze_kinship_speakers(&source_img, &groups, memory, Some(&vision_model))
                .await;
            if !hints.is_empty() {
                durations.insert("VISION_SPEAKER".into(), round2(tv.elapsed().as_secs_f64()));
            }
            hints
        } else {
            HashMap::new()
        };

        let t0 = Instant::now();
        let source_lang_hint = if effective_lang == OcrLanguage::Auto {
            None
        } else {
            Some(effective_lang.as_str())
        };
        let tl_res = self
            .translator
            .translate_groups_full(
                &mut groups,
                provider,
                model_override,
                fallback_override,
                glossary,
                memory,
                chapter_context,
                chapter_label,
                if vision_hints.is_empty() {
                    None
                } else {
                    Some(&vision_hints)
                },
                source_lang_hint,
                Some(&enclosed_hints),
                polish_enabled,
            )
            .await?;
        durations.insert("TRANSLATION".into(), round2(t0.elapsed().as_secs_f64()));
        std::fs::write(
            page_meta_dir.join("translations.json"),
            serde_json::to_string_pretty(&tl_res)?,
        )?;

        Ok(TranslatedPageWork {
            input_path: input_path.to_path_buf(),
            output_path: output_path.to_path_buf(),
            page_meta_dir: page_meta_dir.to_path_buf(),
            source_img,
            ocr_result,
            neural_text_mask,
            ocr_seconds,
            groups,
            surface_map: Some(surface_map),
            durations,
            total_started,
            stamp_logo,
            passthrough: false,
        })
    }

    /// Stage 4–8 (CPU-bound): MI-GAN/LaMa cleaning, Typesetting v5,
    /// Branding/Cropping, Quality V2 validation, and PNG persistence.
    fn render_translated_page(
        &self,
        work: TranslatedPageWork,
    ) -> Result<(PipelineStatus, Vec<DialogueGroup>, Vec<comic_core::TypesetGroupReport>)> {
        let TranslatedPageWork {
            input_path,
            output_path,
            page_meta_dir,
            source_img,
            ocr_result,
            neural_text_mask,
            ocr_seconds,
            mut groups,
            surface_map,
            mut durations,
            total_started,
            stamp_logo,
            passthrough,
        } = work;
        let (w, h) = source_img.dimensions();

        if passthrough {
            let mut out_img = source_img;
            let banner_path = self.cfg.root_dir.join("assets/branding/banner.png");
            let mut logo_cfg = LogoStampConfig::from(&self.cfg);
            if !stamp_logo {
                logo_cfg.enabled = false;
            }
            let mut inpaint_cb = |im: &mut RgbImage, rect: comic_core::BBox, bounds: comic_core::BBox| {
                self.clean
                    .inpaint_rect_within_bounds(im, rect, bounds)
                    .unwrap_or(false)
            };
            let _brand_report = apply_full_page_branding_with_inpaint(
                &mut out_img,
                &ocr_result,
                &logo_cfg,
                &banner_path,
                Some(&mut inpaint_cb),
            );
            out_img.save(page_meta_dir.join("cleaned.png"))?;
            out_img.save(&output_path)?;

            let promo_only = is_promo_only_page(&ocr_result);
            let status = PipelineStatus {
                status: "COMPLETED".into(),
                stage: "DONE".into(),
                input: input_path.to_string_lossy().to_string(),
                output: output_path.to_string_lossy().to_string(),
                job_dir: page_meta_dir.to_string_lossy().to_string(),
                durations,
                seconds: round2(total_started.elapsed().as_secs_f64() + ocr_seconds),
                dimensions: [out_img.width(), out_img.height()],
                ocr_regions: ocr_result.region_count,
                translated_groups: 0,
                review_ids: vec![],
                peak_rss_mb: ocr_result.peak_rss_mb,
                pipeline_engine: "rust-v5".into(),
                layout_engine: "v5".into(),
                hybrid_mode: self.clean.active_inpaint_mode_label().into(),
                passthrough: true,
                passthrough_reason: Some(if promo_only {
                    "SOURCE_PROMO_ONLY".into()
                } else {
                    "NO_SAFE_DIALOGUE_PASSTHROUGH".into()
                }),
                error: None,
            };
            std::fs::write(
                page_meta_dir.join("pipeline-status.json"),
                serde_json::to_string_pretty(&status)?,
            )?;
            return Ok((status, vec![], vec![]));
        }

        // Reuse precomputed Surface Analysis V2 (computed prior to translation for context hints)
        let surface_map = match surface_map {
            Some(sm) => sm,
            None => {
                let t0 = Instant::now();
                let sm = analyze_surfaces(&source_img, &groups);
                durations.insert("SURFACE_ANALYSIS_V2".into(), round2(t0.elapsed().as_secs_f64()));
                std::fs::write(
                    page_meta_dir.join("surface-map.json"),
                    serde_json::to_string_pretty(&sm)?,
                )?;
                sm
            }
        };

        // Stage 5: Text Removal + Neural ONNX Inpainting (MI-GAN fast CPU / LaMa) with optional CTD pixel mask
        let t0 = Instant::now();
        let (cleaned_img, _debug_mask, removal_report) = self.clean.clean_page_with_text_mask(
            &source_img,
            &groups,
            &surface_map,
            neural_text_mask.as_ref(),
        )?;
        durations.insert("REMOVAL".into(), round2(t0.elapsed().as_secs_f64()));
        cleaned_img.save(page_meta_dir.join("cleaned.png"))?;
        std::fs::write(
            page_meta_dir.join("removal-report.json"),
            serde_json::to_string_pretty(&removal_report)?,
        )?;

        // Stage 6: Typesetting v5 (in-memory)
        let t0 = Instant::now();
        let (mut typeset_img, mut typeset_report) = self.typeset.typeset_page(
            &cleaned_img,
            &source_img,
            &groups,
            &surface_map,
            &removal_report,
        )?;
        durations.insert("TYPESETTING".into(), round2(t0.elapsed().as_secs_f64()));

        // Stage 7: Branding (crop raw intro/outro credit cards + MI-GAN/LaMa mid-page pill replacement + corner logo stamp)
        let t0 = Instant::now();
        let banner_path = self.cfg.root_dir.join("assets/branding/banner.png");
        let mut logo_cfg = LogoStampConfig::from(&self.cfg);
        if !stamp_logo {
            logo_cfg.enabled = false;
        }
        let mut inpaint_cb = |im: &mut RgbImage, rect: comic_core::BBox, bounds: comic_core::BBox| {
            self.clean
                .inpaint_rect_within_bounds(im, rect, bounds)
                .unwrap_or(false)
        };
        let brand_report = apply_full_page_branding_with_inpaint(
            &mut typeset_img,
            &ocr_result,
            &logo_cfg,
            &banner_path,
            Some(&mut inpaint_cb),
        );
        durations.insert("BRANDING".into(), round2(t0.elapsed().as_secs_f64()));

        // Keep cleaned.png and Bubble Editor coordinates aligned when top/bottom raw credit cards
        // or mid-chapter QR promo banners were cropped/spliced out.
        let out_w = typeset_img.width();
        let out_h = typeset_img.height();
        let crop_top = brand_report.crop_top;
        let crop_end = h.saturating_sub(brand_report.crop_bottom);
        let clean_h = crop_end
            .saturating_sub(crop_top)
            .saturating_sub(brand_report.spliced_removed_height);
        if brand_report.crop_top > 0
            || brand_report.crop_bottom > 0
            || brand_report.spliced_removed_height > 0
        {
            let cropped_clean = crop_and_splice_image(
                &cleaned_img,
                crop_top,
                crop_end,
                &brand_report.spliced_bands,
            );
            cropped_clean.save(page_meta_dir.join("cleaned.png"))?;

            groups.retain_mut(|g| {
                let Some(ny) = map_y_after_crop_and_splice(
                    g.bbox.y,
                    crop_top,
                    crop_end,
                    &brand_report.spliced_bands,
                ) else {
                    return false;
                };
                g.bbox.y = ny;
                for rb in &mut g.region_bboxes {
                    if let Some(rny) = map_y_after_crop_and_splice(
                        rb.y,
                        crop_top,
                        crop_end,
                        &brand_report.spliced_bands,
                    ) {
                        rb.y = rny;
                    }
                }
                true
            });
            typeset_report.results.retain_mut(|r| {
                let Some(ny) = map_y_after_crop_and_splice(
                    r.bbox.y,
                    crop_top,
                    crop_end,
                    &brand_report.spliced_bands,
                ) else {
                    return false;
                };
                r.bbox.y = ny;
                true
            });
        }
        if brand_report.crop_top > 0
            || brand_report.crop_bottom > 0
            || brand_report.spliced_removed_height > 0
            || brand_report.banner_appended_height > 0
        {
            typeset_report.output_dimensions = [out_w, out_h];
        }
        std::fs::write(
            page_meta_dir.join("typeset-report.json"),
            serde_json::to_string_pretty(&typeset_report)?,
        )?;

        // Stage 8: Quality V2 Validation + Export
        let t0 = Instant::now();
        let expected_dims = [
            w,
            clean_h.saturating_add(brand_report.banner_appended_height),
        ];
        let qc = validate_quality_v2(
            expected_dims,
            [out_w, out_h],
            &removal_report,
            &typeset_report,
        );
        durations.insert("QUALITY_V2".into(), round2(t0.elapsed().as_secs_f64()));
        std::fs::write(
            page_meta_dir.join("quality-report.json"),
            serde_json::to_string_pretty(&qc)?,
        )?;

        if !qc.dimensions_match {
            return Err(anyhow!(
                "Dimension safety failed: {:?} != {:?}",
                expected_dims,
                [out_w, out_h]
            ));
        }
        typeset_img.save(&output_path)?;

        let mut review_ids: Vec<String> = typeset_report
            .results
            .iter()
            .filter(|r| r.status == "NEEDS_REVIEW")
            .map(|r| r.id.clone())
            .collect();
        for g in &groups {
            if !g.is_promo
                && !comic_translate::should_skip_tiny_sfx(&g.text, g.is_sfx)
                && comic_translate::contains_source_cjk_script(&g.translation)
            {
                review_ids.push(format!("{}:SOURCE_SCRIPT_REMAINING", g.id));
            }
        }
        if qc.status != "PASS" {
            for r in &qc.review_reasons {
                review_ids.push(format!("quality:{r}"));
            }
        }
        review_ids.sort();
        review_ids.dedup();

        let snap = SystemSnapshot::capture();
        let status = PipelineStatus {
            status: if review_ids.is_empty() {
                "COMPLETED".into()
            } else {
                "REVIEW".into()
            },
            stage: "DONE".into(),
            input: input_path.to_string_lossy().to_string(),
            output: output_path.to_string_lossy().to_string(),
            job_dir: page_meta_dir.to_string_lossy().to_string(),
            durations,
            seconds: round2(total_started.elapsed().as_secs_f64()),
            dimensions: [out_w, out_h],
            ocr_regions: ocr_result.region_count,
            translated_groups: groups.len(),
            review_ids,
            peak_rss_mb: round2(snap.process_rss_mb.max(ocr_result.peak_rss_mb)),
            pipeline_engine: "rust-v5".into(),
            layout_engine: "v5".into(),
            hybrid_mode: removal_report.mode.clone(),
            passthrough: false,
            passthrough_reason: None,
            error: None,
        };
        std::fs::write(
            page_meta_dir.join("pipeline-status.json"),
            serde_json::to_string_pretty(&status)?,
        )?;

        Ok((status, groups, typeset_report.results))
    }

    /// Continue page pipeline from a prefetched `(source_img, ocr_result)` pair (single-page sync helper).
    #[allow(clippy::too_many_arguments)]
    async fn process_prefetched_page(
        &self,
        input_path: &Path,
        output_path: &Path,
        page_meta_dir: &Path,
        prefetched: PrefetchedPage,
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_override: Option<&[String]>,
        memory: &ComicMemory,
        glossary: &HashMap<String, String>,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
        min_y: i32,
        stamp_logo: bool,
        source_lang: OcrLanguage,
    ) -> Result<(PipelineStatus, Vec<DialogueGroup>, Vec<comic_core::TypesetGroupReport>)> {
        let work = self
            .translate_prefetched_page(
                input_path,
                output_path,
                page_meta_dir,
                prefetched,
                provider,
                model_override,
                fallback_override,
                memory,
                glossary,
                chapter_context,
                chapter_label,
                min_y,
                stamp_logo,
                source_lang,
            )
            .await?;
        self.render_translated_page(work)
    }

    /// Process a queued job end-to-end (handles both normal translation jobs and `clean_only` jobs).
    pub async fn execute_job(self: &Arc<Self>, job: &JobRow) -> Result<()> {
        let clean_only = job
            .options
            .get("clean_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if clean_only {
            return self.execute_clean_only_job(job);
        }

        let input_path = PathBuf::from(&job.input_path);
        let job_root = input_path
            .parent()
            .and_then(|p| p.parent())
            .ok_or_else(|| anyhow!("invalid job input_path layout: {}", job.input_path))?
            .to_path_buf();
        let original_dir = job_root.join("original");
        let output_dir = job_root.join("output");
        let metadata_dir = job_root.join("metadata");
        std::fs::create_dir_all(&output_dir)?;
        std::fs::create_dir_all(&metadata_dir)?;

        let mut source_pages = collect_source_images(&input_path, &original_dir)?;
        if source_pages.is_empty() {
            return Err(anyhow!("job has no input images"));
        }
        let dropped_promos = filter_trailing_promo_pages(&mut source_pages);
        if dropped_promos > 0 {
            info!(
                job_id = %job.id,
                dropped = dropped_promos,
                remaining = source_pages.len(),
                "Dropped trailing cross-series promo/ad outro page(s)"
            );
        }

        // Optional lossless joining (`raw_input_mode = "joined"`), PLUS automatic lossless joining
        // for short-sliced webtoon chapters (e.g. Naver's 78 slices of 690x1600) so dialogue boxes
        // crossing slice seams never get cut in half (`A3`) and processing runs ~2x faster!
        let raw_mode = job
            .options
            .get("raw_input_mode")
            .and_then(|v| v.as_str())
            .unwrap_or("original");
        let auto_join = raw_mode != "no_join"
            && raw_mode != "strict_original"
            && should_auto_join_short_slices(&source_pages);
        if (raw_mode == "joined" || auto_join) && source_pages.len() > 1 {
            if auto_join && raw_mode != "joined" {
                info!(
                    job_id = %job.id,
                    slices = source_pages.len(),
                    "Auto-joining short uniform-width webtoon slices at clean gutters to prevent seam cuts"
                );
            }
            self.db.update_job_progress(&job.id, "JOINING", 0.03)?;
            source_pages =
                prepare_joined_inputs(&source_pages, &job_root.join("prepared-joined-v1"), 15000, 4000)?;
        }

        if raw_mode != "strict_original" && source_pages.len() > 1 {
            let (rebalanced, healed) = comic_core::raw_join::rebalance_sliced_bubble_seams(
                &source_pages,
                &job_root.join("prepared-seam-fixed"),
                480,
            )?;
            if healed > 0 {
                info!(
                    job_id = %job.id,
                    healed_seams = healed,
                    "Rebalanced strip seams that sliced directly through speech bubbles"
                );
                source_pages = rebalanced;
            }
        }

        let provider = ProviderKind::from_str_lossy(
            job.options
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or(&self.cfg.default_provider),
        );
        let title_slug = job
            .options
            .get("title_slug")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let chapter_label = job.options.get("chapter").and_then(|v| v.as_str());
        let min_y = job
            .options
            .get("min_y")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let mut source_lang = self.resolve_job_source_language(job);
        if source_lang != OcrLanguage::Auto {
            info!(
                job_id = %job.id,
                source_lang = source_lang.as_str(),
                rtl = source_lang.is_rtl(),
                vertical = source_lang.supports_vertical(),
                "Using multilingual RAW OCR & translation mode"
            );
        }

        // Read dynamic model overrides from SQLite `settings` (matches production queue_worker.py)
        let db_model = self.db.get_setting("ninerouter_model", "")?;
        let model_override = if !db_model.is_empty() {
            Some(db_model)
        } else {
            None
        };
        let db_fallbacks = self.db.get_setting("ninerouter_fallback_models", "")?;
        let fallback_list: Vec<String> = db_fallbacks
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let fallback_slice = if fallback_list.is_empty() {
            None
        } else {
            Some(fallback_list.as_slice())
        };

        let memory = if !title_slug.is_empty() {
            ComicMemory::load_for_slug(&self.cfg.memory_dir, title_slug)
        } else {
            ComicMemory::default()
        };
        let glossary = HashMap::new();
        let ctx_path = metadata_dir.join("chapter-context.json");
        let mut chapter_ctx = ChapterContext::load(&ctx_path);

        let total_pages = source_pages.len();
        let mut rendered_pages = Vec::with_capacity(total_pages);
        let mut chapter_dialogue_pairs: Vec<(String, String)> = Vec::new();
        let mut total_reviews = 0i64;
        let mut next_ocr: Option<tokio::task::JoinHandle<Result<PrefetchedPage>>> = None;
        let mut pending_render: Option<PendingRender> = None;

        for (idx, page_path) in source_pages.iter().enumerate() {
            if self.db.is_job_cancelled(&job.id)? {
                if let Some(handle) = next_ocr.take() {
                    handle.abort();
                }
                if let Some(pr) = pending_render.take() {
                    pr.handle.abort();
                }
                info!(job_id = %job.id, "Job cancelled mid-flight");
                return Ok(());
            }

            let page_num = idx + 1;
            let page_meta = metadata_dir.join(format!("page-{page_num:03}"));
            let stem = page_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("{page_num:03}"));
            let out_png = output_dir.join(format!("{stem}.png"));
            let out_filename = page_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("{page_num:03}.png"));

            let base_progress = idx as f64 / total_pages as f64;
            self.db.update_job_progress(
                &job.id,
                &format!("PAGE {page_num}/{total_pages}"),
                (base_progress + 0.05).min(0.95),
            )?;

            // 1. Collect prefetched OCR for current page (or run on blocking pool for page 1)
            let prefetched = if let Some(handle) = next_ocr.take() {
                handle
                    .await
                    .map_err(|e| anyhow!("OCR prefetch task failed: {e}"))??
            } else {
                let rt = Arc::clone(self);
                let path_owned = page_path.clone();
                let lang_now = source_lang;
                tokio::task::spawn_blocking(move || rt.decode_and_ocr_page(&path_owned, lang_now))
                    .await
                    .map_err(|e| anyhow!("OCR task failed: {e}"))??
            };

            // Lock onto auto-detected non-Latin script (Ko/Ja/Zh) for remaining pages of this chapter
            if source_lang == OcrLanguage::Auto && prefetched.detected_lang != OcrLanguage::Auto {
                source_lang = prefetched.detected_lang;
                info!(
                    job_id = %job.id,
                    page = page_num,
                    detected_lang = source_lang.as_str(),
                    "Auto-detected RAW language; locking for remaining chapter pages"
                );
            }

            // 2. Immediately prefetch OCR for page N+1 on CPU while page N runs network LLM
            //    and page N-1 finishes Clean/MI-GAN/Typeset/Branding in the background!
            if idx + 1 < total_pages {
                let rt = Arc::clone(self);
                let next_path = source_pages[idx + 1].clone();
                let lang_next = source_lang;
                next_ocr = Some(tokio::task::spawn_blocking(move || {
                    rt.decode_and_ocr_page(&next_path, lang_next)
                }));
            }

            // Erase 100% of raw scanlator pills/banners on every strip, but stamp Ryukomik's corner
            // logo ONLY on the final strip of the chapter so middle slices stay clean (`A7`).
            let stamp_logo = page_num == total_pages;

            // 3. Run sequential LLM translation for page N (overlaps with page N-1 CPU render!)
            let translated_res = self
                .translate_prefetched_page(
                    page_path,
                    &out_png,
                    &page_meta,
                    prefetched,
                    provider,
                    model_override.as_deref(),
                    fallback_slice,
                    &memory,
                    &glossary,
                    &mut chapter_ctx,
                    chapter_label,
                    min_y,
                    stamp_logo,
                    source_lang,
                )
                .await;
            let work = match translated_res {
                Ok(w) => w,
                Err(err) => {
                    if let Some(handle) = next_ocr.take() {
                        handle.abort();
                    }
                    if let Some(pr) = pending_render.take() {
                        pr.handle.abort();
                    }
                    return Err(err);
                }
            };
            chapter_ctx.save(&ctx_path);

            for g in &work.groups {
                if !g.is_promo && !g.translation.trim().is_empty() {
                    chapter_dialogue_pairs.push((g.text.clone(), g.translation.clone()));
                }
            }

            // 4. Drain previous page's background render (keeps DB order exact & bounds RAM to 1 strip)
            if let Some(prev) = pending_render.take() {
                let (status, groups, ts_results) = prev
                    .handle
                    .await
                    .map_err(|e| anyhow!("Page render task failed: {e}"))??;
                total_reviews += status.review_ids.len() as i64;
                self.db.persist_page_result(
                    &job.id,
                    &prev.out_filename,
                    status.dimensions[0],
                    status.dimensions[1],
                    &status.status,
                    &prev.out_png,
                    &prev.page_meta,
                    &groups,
                    &ts_results,
                )?;
                rendered_pages.push(prev.out_png);
            }

            // 5. Spawn CPU render for page N so page N+1 can immediately start LLM translation!
            let rt_render = Arc::clone(self);
            let render_handle =
                tokio::task::spawn_blocking(move || rt_render.render_translated_page(work));
            pending_render = Some(PendingRender {
                out_filename,
                out_png,
                page_meta,
                handle: render_handle,
            });
        }

        // Drain final page's background render
        if let Some(last) = pending_render.take() {
            let (status, groups, ts_results) = last
                .handle
                .await
                .map_err(|e| anyhow!("Final page render task failed: {e}"))??;
            total_reviews += status.review_ids.len() as i64;
            self.db.persist_page_result(
                &job.id,
                &last.out_filename,
                status.dimensions[0],
                status.dimensions[1],
                &status.status,
                &last.out_png,
                &last.page_meta,
                &groups,
                &ts_results,
            )?;
            rendered_pages.push(last.out_png);
        }

        // Run final Chapter WebP ZIP export (CPU) in parallel with Memory Learning (network LLM)!
        self.db.update_job_progress(&job.id, "EXPORT", 0.96)?;
        let final_out = PathBuf::from(&job.output_path);
        let pages_for_export = rendered_pages.clone();
        let export_out = final_out.clone();
        let export_fut = tokio::task::spawn_blocking(move || -> Result<()> {
            if export_out
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
            {
                build_chapter_webp_archive(&pages_for_export, &HashMap::new(), &export_out)?;
            } else if let Some(first) = pages_for_export.first() {
                if let Some(parent) = export_out.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(first, &export_out)?;
            }
            Ok(())
        });

        let memory_fut = async {
            if !title_slug.is_empty()
                && title_slug != "tanpa-judul"
                && !chapter_dialogue_pairs.is_empty()
            {
                let comic_title = job
                    .options
                    .get("comic_title")
                    .or_else(|| job.options.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(title_slug);
                let ch_str = chapter_label.unwrap_or("1");
                if let Ok(learned) = self
                    .translator
                    .extract_chapter_memory_update(
                        comic_title,
                        ch_str,
                        &chapter_dialogue_pairs,
                        &memory,
                        provider,
                        model_override.as_deref(),
                        fallback_slice,
                    )
                    .await
                {
                    let mut updated_mem =
                        ComicMemory::load_for_slug(&self.cfg.memory_dir, title_slug);
                    updated_mem.merge_learned_chapter(
                        ch_str,
                        learned.terminology,
                        learned.relationships,
                        learned.summary,
                        comic_core::now_unix_f64(),
                    );
                    if let Err(err) = updated_mem.save_for_slug(&self.cfg.memory_dir, title_slug) {
                        tracing::warn!(slug = title_slug, error = %err, "Failed to save updated comic memory");
                    } else {
                        info!(
                            slug = title_slug,
                            chapter = ch_str,
                            terms = updated_mem.terminology.len(),
                            rels = updated_mem.relationships.len(),
                            "Updated persistent comic memory after chapter"
                        );
                    }
                }
            }
        };

        let (export_join_res, _) = tokio::join!(export_fut, memory_fut);
        export_join_res.map_err(|e| anyhow!("Export ZIP task failed: {e}"))??;

        let final_status = if total_reviews > 0 {
            "REVIEW"
        } else {
            "COMPLETED"
        };
        self.db
            .finish_job(&job.id, final_status, "DONE", 1.0, total_reviews, None)?;
        info!(job_id = %job.id, pages = total_pages, status = final_status, "Job finished");
        Ok(())
    }

    /// Clean-only mode: crop/cut bands + stamp Ryukomik logo + build WebP ZIP (no OCR/LLM).
    fn execute_clean_only_job(&self, job: &JobRow) -> Result<()> {
        let input_path = PathBuf::from(&job.input_path);
        let job_root = input_path
            .parent()
            .and_then(|p| p.parent())
            .ok_or_else(|| anyhow!("invalid job path"))?
            .to_path_buf();
        let original_dir = job_root.join("original");
        let out_dir = job_root.join("output/clean");
        let meta_root = job_root.join("metadata");
        std::fs::create_dir_all(&out_dir)?;
        std::fs::create_dir_all(&meta_root)?;

        self.db.update_job_progress(&job.id, "CLEANING", 0.1)?;
        let pages = collect_source_images(&input_path, &original_dir)?;
        if pages.is_empty() {
            return Err(anyhow!("clean-only job has no source pages"));
        }

        let crop_top = job.options.get("crop_top").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let crop_bottom = job.options.get("crop_bottom").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let cut_start = job.options.get("cut_start").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let cut_end = job.options.get("cut_end").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let logo_cfg = LogoStampConfig::from(&self.cfg);

        let mut cleaned_pages = Vec::with_capacity(pages.len());
        for (idx, src) in pages.iter().enumerate() {
            let mut img = image::open(src)?.to_rgb8();
            if cut_end > cut_start && cut_start > 0 {
                img = cut_middle_band(&img, cut_start, cut_end);
            }
            if crop_top > 0 || crop_bottom > 0 {
                img = comic_branding::export::apply_vertical_crop(
                    &img,
                    PageCrop {
                        crop_top,
                        crop_bottom,
                    },
                );
            }
            if idx + 1 == pages.len() && logo_cfg.enabled {
                let banner_path = self.cfg.root_dir.join("assets/branding/banner.png");
                let _ = comic_branding::credits::append_ryukomik_outro_banner(&mut img, &banner_path);
            }

            let stem = src
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("{:03}", idx + 1));
            let dst = out_dir.join(format!("{stem}-clean.png"));
            img.save(&dst)?;

            let pmeta = meta_root.join(format!("page-{:03}", idx + 1));
            std::fs::create_dir_all(&pmeta)?;
            let _ = std::fs::copy(src, pmeta.join("original.png"));
            let _ = std::fs::copy(&dst, pmeta.join("cleaned.png"));

            self.db.persist_page_result(
                &job.id,
                &format!("{stem}.png"),
                img.width(),
                img.height(),
                "COMPLETED",
                &dst,
                &pmeta,
                &[],
                &[],
            )?;
            cleaned_pages.push(dst);
        }

        let archive = PathBuf::from(&job.output_path);
        build_chapter_webp_archive(&cleaned_pages, &HashMap::new(), &archive)?;
        self.db
            .finish_job(&job.id, "COMPLETED", "DONE", 1.0, 0, None)?;
        Ok(())
    }
}

fn collect_source_images(input_path: &Path, original_dir: &Path) -> Result<Vec<PathBuf>> {
    let dir = if original_dir.is_dir() {
        original_dir
    } else if input_path.is_dir() {
        input_path
    } else {
        return Ok(vec![input_path.to_path_buf()]);
    };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() {
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if SUPPORTED_INPUT_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    Ok(files)
}

fn cut_middle_band(img: &RgbImage, cut_start: u32, cut_end: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    let a = cut_start.min(h);
    let b = cut_end.min(h);
    if b <= a || (a == 0 && b == h) {
        return img.clone();
    }
    let new_h = a + (h - b);
    let mut out = RgbImage::new(w, new_h);
    if a > 0 {
        let top = imageops::crop_imm(img, 0, 0, w, a).to_image();
        imageops::replace(&mut out, &top, 0, 0);
    }
    if b < h {
        let bot = imageops::crop_imm(img, 0, b, w, h - b).to_image();
        imageops::replace(&mut out, &bot, 0, a as i64);
    }
    out
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Detect and remove trailing scanlator cross-series promo poster / square ad cards
/// appended at the end of vertical webtoon chapters (e.g. MistScans 1500x2000 "EVIL ALCHEMIST"
/// poster or 864x864 square card at the end of a 720px/800px webtoon chapter).
/// Only triggers on multi-page vertical webtoon chapters (`len >= 4`, `median_ar >= 2.5`),
/// never on standard manga pages or same-width story strips.
fn filter_trailing_promo_pages(pages: &mut Vec<PathBuf>) -> usize {
    if pages.len() < 4 {
        return 0;
    }
    let dims: Vec<Option<(u32, u32)>> = pages
        .iter()
        .map(|p| image::image_dimensions(p).ok())
        .collect();
    let drop_n = count_trailing_promo_pages_to_drop(&dims);
    if drop_n > 0 && drop_n < pages.len() {
        let new_len = pages.len() - drop_n;
        pages.truncate(new_len);
        return drop_n;
    }
    0
}

fn count_trailing_promo_pages_to_drop(dims: &[Option<(u32, u32)>]) -> usize {
    if dims.len() < 4 {
        return 0;
    }
    // Compute canonical chapter strip width & aspect ratio from all pages excluding the last 2
    let body = &dims[..dims.len().saturating_sub(2).max(2)];
    let mut widths: Vec<u32> = body.iter().flatten().map(|&(w, _)| w).filter(|&w| w > 0).collect();
    let mut ars: Vec<f64> = body
        .iter()
        .flatten()
        .filter(|&&(w, h)| w > 0 && h > 0)
        .map(|&(w, h)| h as f64 / w as f64)
        .collect();
    if widths.len() < 2 || ars.len() < 2 {
        return 0;
    }
    widths.sort_unstable();
    ars.sort_by(|a, b| a.total_cmp(b));
    let median_w = widths[widths.len() / 2] as f64;
    let median_ar = ars[ars.len() / 2];

    // Only apply to vertical webtoon chapters (median strip height >= 2.5x width)
    if median_ar < 2.5 {
        return 0;
    }

    let mut drop_n = 0usize;
    for slot in dims.iter().rev().take(2) {
        let Some((w, h)) = *slot else {
            break;
        };
        if w == 0 || h == 0 {
            break;
        }
        let ar = h as f64 / w as f64;
        // Trailing cross-series poster (1500x2000) or square promo card (864x864) has wider
        // outlier resolution (>= 1.18x canonical strip width) and non-strip aspect ratio (<= 2.2)
        if (w as f64) >= median_w * 1.18 && ar <= 2.2 {
            drop_n += 1;
        } else {
            break;
        }
    }
    drop_n
}

/// Returns `true` when an uploaded chapter consists of many uniform-width short vertical slices
/// (e.g. Naver/Kakao 690x1600 × 78 slices) where processing per-slice would cut dialogue boxes
/// across horizontal seams (`A3`). Never triggers on standard 8–15 long webtoon strips or manga pages.
fn should_auto_join_short_slices(pages: &[PathBuf]) -> bool {
    if pages.len() < 16 {
        return false;
    }
    let dims: Vec<Option<(u32, u32)>> = pages
        .iter()
        .map(|p| image::image_dimensions(p).ok())
        .collect();
    should_auto_join_dims(&dims)
}

fn should_auto_join_dims(dims: &[Option<(u32, u32)>]) -> bool {
    if dims.len() < 16 {
        return false;
    }
    let valid: Vec<(u32, u32)> = dims
        .iter()
        .flatten()
        .copied()
        .filter(|&(w, h)| w > 0 && h > 0)
        .collect();
    if valid.len() < 16 {
        return false;
    }
    let mut widths: Vec<u32> = valid.iter().map(|&(w, _)| w).collect();
    let mut heights: Vec<u32> = valid.iter().map(|&(_, h)| h).collect();
    widths.sort_unstable();
    heights.sort_unstable();
    let median_w = widths[widths.len() / 2];
    let median_h = heights[heights.len() / 2];
    if median_w < 300 || median_w > 1100 || median_h > 2600 {
        return false;
    }
    // Must be mostly uniform width (webtoon slices) and vertical aspect ratio >= 1.5
    let same_width_count = valid
        .iter()
        .filter(|&&(w, _)| (w as i64 - median_w as i64).abs() <= 4)
        .count();
    let ar = median_h as f64 / median_w as f64;
    same_width_count * 100 >= valid.len() * 85 && ar >= 1.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_join_triggers_only_on_short_uniform_webtoon_slices() {
        // Naver 78 slices of 690x1600 -> auto-join!
        let naver = vec![Some((690, 1600)); 78];
        assert!(should_auto_join_dims(&naver));

        // Standard 8 long strips of 690x14000 (Savage And Beauty) -> do NOT auto-join
        let savage = vec![Some((690, 14000)); 8];
        assert!(!should_auto_join_dims(&savage));

        // Standard 20-page Japanese manga (1200x1700, wide + AR < 1.5) -> do NOT auto-join
        let manga = vec![Some((1200, 1700)); 20];
        assert!(!should_auto_join_dims(&manga));
    }

    #[test]
    fn drops_trailing_mistscans_promo_posters_on_webtoon_chapters_only() {
        // Psycho Apartment Ch.8: 9x 800px strips + 1500x2000 Evil Alchemist poster
        let ch8 = vec![
            Some((800, 15268)),
            Some((800, 16539)),
            Some((800, 15899)),
            Some((800, 5313)),
            Some((1500, 2000)),
        ];
        assert_eq!(count_trailing_promo_pages_to_drop(&ch8), 1);

        // Psycho Apartment Ch.9: 10x 720px strips + 864x864 square card + 1500x2000 poster
        let ch9 = vec![
            Some((720, 12336)),
            Some((720, 14259)),
            Some((720, 6508)),
            Some((864, 864)),
            Some((1500, 2000)),
        ];
        assert_eq!(count_trailing_promo_pages_to_drop(&ch9), 2);

        // Normal webtoon with same-width short ending strip must NOT drop anything
        let normal_wt = vec![
            Some((800, 12000)),
            Some((800, 11000)),
            Some((800, 9500)),
            Some((800, 1200)),
        ];
        assert_eq!(count_trailing_promo_pages_to_drop(&normal_wt), 0);

        // Standard manga chapter (all ~1200x1700) must NOT drop anything
        let manga = vec![
            Some((1200, 1700)),
            Some((1200, 1700)),
            Some((1200, 1700)),
            Some((1500, 2000)),
        ];
        assert_eq!(count_trailing_promo_pages_to_drop(&manga), 0);
    }
}
