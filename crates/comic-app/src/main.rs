mod cleanup;
mod downloader;
mod pipeline;
mod server;
mod worker;

use anyhow::Result;
use clap::{Parser, Subcommand};
use comic_branding::{LogoStampConfig, export::encode_webp_bytes, stamp_logo_in_memory};
use comic_clean::analyze_surfaces;
use comic_core::{AppConfig, BBox, DialogueGroup, resource::SystemSnapshot};
use comic_translate::{ChapterContext, ComicMemory, ProviderKind};
use pipeline::PipelineRuntime;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;
use tracing::info;

#[derive(Parser)]
#[command(
    name = "comic-auto",
    version,
    about = "Ryukomik Comic-Auto — Full-Rust single-binary OCR, Translation, LaMa Inpainting, Typesetting v5, Web App & Queue Worker"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the unified HTTP API, Web App Dashboard UI, and background worker
    Serve {
        #[arg(long, env = "TRANSLATOR_API_HOST")]
        host: Option<String>,
        #[arg(long, env = "TRANSLATOR_API_PORT")]
        port: Option<u16>,
        /// Run API + UI without starting the background queue worker
        #[arg(long, default_value_t = false)]
        no_worker: bool,
    },
    /// Translate a single comic page from CLI (replaces translate.py)
    Translate {
        input: PathBuf,
        output: PathBuf,
        #[arg(long, default_value = "9router")]
        provider: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        chapter: Option<String>,
        #[arg(long, default_value_t = 0)]
        min_y: i32,
        #[arg(long)]
        job_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        no_logo: bool,
        /// RAW source language: auto, en, ko, ja, zh
        #[arg(long, default_value = "auto")]
        lang: String,
    },
    /// Initialize or inspect the SQLite database
    Db {
        #[command(subcommand)]
        action: DbCommands,
    },
    /// Run ONNX OCR + dialogue grouping on an image and print JSON
    Ocr {
        image: PathBuf,
        /// RAW source language: auto, en, ko, ja, zh
        #[arg(long, default_value = "auto")]
        lang: String,
    },
    /// Benchmark in-memory OCR, surface, cleaning, LaMa, typesetting, branding & WebP on an image
    Benchmark {
        /// Optional image path; if omitted, synthesizes a 800x6000 webtoon strip with 10 bubbles
        image: Option<PathBuf>,
        /// Optional production `translations.json` to supply real translations for offline visual/LaMa testing
        #[arg(long)]
        translations: Option<PathBuf>,
        /// Optional path to write the final rendered PNG for visual inspection
        #[arg(long)]
        save_output: Option<PathBuf>,
        /// RAW source language: auto, en, ko, ja, zh
        #[arg(long, default_value = "auto")]
        lang: String,
    },
}

#[derive(Subcommand)]
enum DbCommands {
    Init,
    Status,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "comic_app=info,comic_ocr=info,comic_clean=info,comic_translate=info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let mut cfg = AppConfig::from_env();

    match cli.command {
        Commands::Serve {
            host,
            port,
            no_worker,
        } => {
            if let Some(h) = host {
                cfg.api_host = h;
            }
            if let Some(p) = port {
                cfg.api_port = p;
            }
            let runtime = PipelineRuntime::build(cfg)?;
            if !no_worker {
                worker::spawn_background_worker(runtime.clone());
            }
            server::run_server(runtime).await?;
        }
        Commands::Translate {
            input,
            output,
            provider,
            model,
            chapter,
            min_y,
            job_dir,
            no_logo,
            lang,
        } => {
            let runtime = PipelineRuntime::build(cfg)?;
            let meta_dir = job_dir.unwrap_or_else(|| {
                let stem = input
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "page".into());
                runtime.cfg.root_dir.join("output").join(format!("{stem}-job"))
            });
            let mut ctx = ChapterContext::default();
            let source_lang = comic_ocr::OcrLanguage::from_str_lossy(&lang);
            let (status, _, _) = runtime
                .process_single_page(
                    &input,
                    &output,
                    &meta_dir,
                    ProviderKind::from_str_lossy(&provider),
                    model.as_deref(),
                    None,
                    &ComicMemory::default(),
                    &HashMap::new(),
                    &mut ctx,
                    chapter.as_deref(),
                    min_y,
                    !no_logo,
                    source_lang,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        Commands::Db { action } => {
            let db = comic_core::Database::new(&cfg.db_path);
            match action {
                DbCommands::Init => {
                    db.init()?;
                    println!("Initialized SQLite DB at {}", db.path().display());
                }
                DbCommands::Status => {
                    db.init()?;
                    let counts = db.queue_status_counts()?;
                    let snap = SystemSnapshot::capture();
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "db_path": db.path(),
                            "queue": counts,
                            "process_rss_mb": snap.process_rss_mb,
                            "available_ram_mb": snap.available_ram_mb(),
                        }))?
                    );
                }
            }
        }
        Commands::Ocr {
            image: image_path,
            lang,
        } => {
            let runtime = PipelineRuntime::build(cfg)?;
            let loaded = image::open(&image_path)?.to_rgb8();
            let source_lang = comic_ocr::OcrLanguage::from_str_lossy(&lang);
            let (ocr, _, detected_lang) = runtime
                .ocr
                .recognize_page_with_auto_lang(&loaded, source_lang)?;
            let eff_lang = if source_lang == comic_ocr::OcrLanguage::Auto {
                detected_lang
            } else {
                source_lang
            };
            let groups = comic_ocr::group_ocr_regions_with_image(
                &ocr.regions,
                &loaded,
                &comic_ocr::GroupingConfig {
                    rtl_reading_order: eff_lang.is_rtl(),
                    vertical_text_mode: eff_lang.supports_vertical(),
                    ..Default::default()
                },
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "lang": eff_lang.as_str(),
                    "requested_lang": source_lang.as_str(),
                    "ocr": ocr,
                    "groups": groups,
                }))?
            );
        }
        Commands::Benchmark {
            image: image_path,
            translations,
            save_output,
            lang,
        } => {
            let runtime = PipelineRuntime::build(cfg)?;
            let source_lang = comic_ocr::OcrLanguage::from_str_lossy(&lang);
            run_benchmark(
                &runtime,
                image_path.as_deref(),
                translations.as_deref(),
                save_output.as_deref(),
                source_lang,
            )?;
        }
    }
    Ok(())
}

fn run_benchmark(
    runtime: &PipelineRuntime,
    path: Option<&std::path::Path>,
    translations_path: Option<&std::path::Path>,
    save_output: Option<&std::path::Path>,
    source_lang: comic_ocr::OcrLanguage,
) -> Result<()> {
    let mut d_ocr_ms = 0.0f64;
    let mut ocr_opt: Option<comic_core::OcrResult> = None;
    let mut neural_mask_opt: Option<image::GrayImage> = None;
    let (img, mut groups) = if let Some(p) = path {
        let loaded = image::open(p)?.to_rgb8();
        let t_ocr = Instant::now();
        let (ocr, nmask, detected_lang) = if runtime.ocr.models_present() {
            let (o, m, dl) = runtime
                .ocr
                .recognize_page_with_auto_lang(&loaded, source_lang)?;
            (Some(o), m, dl)
        } else {
            (None, None, source_lang)
        };
        let eff_lang = if source_lang == comic_ocr::OcrLanguage::Auto {
            detected_lang
        } else {
            source_lang
        };
        d_ocr_ms = t_ocr.elapsed().as_secs_f64() * 1000.0;
        let gs = ocr
            .as_ref()
            .map(|r| {
                comic_ocr::group_ocr_regions_with_image(
                    &r.regions,
                    &loaded,
                    &comic_ocr::GroupingConfig {
                        rtl_reading_order: eff_lang.is_rtl(),
                        vertical_text_mode: eff_lang.supports_vertical(),
                        ..Default::default()
                    },
                )
            })
            .unwrap_or_default();
        ocr_opt = ocr;
        neural_mask_opt = nmask;
        (loaded, gs)
    } else {
        info!("Synthesizing 800x6000 webtoon strip with 10 enclosed speech bubbles...");
        let mut img = image::RgbImage::from_pixel(800, 6000, image::Rgb([70, 82, 98]));
        let mut gs = Vec::new();
        for i in 0..10u32 {
            let by = 180 + i * 560;
            let bx = if i % 2 == 0 { 110 } else { 380 };
            let bw = 290;
            let bh = 180;
            for y in by..(by + bh) {
                for x in bx..(bx + bw) {
                    let border = x <= bx + 3 || x >= bx + bw - 4 || y <= by + 3 || y >= by + bh - 4;
                    img.put_pixel(
                        x,
                        y,
                        if border {
                            image::Rgb([12, 12, 12])
                        } else {
                            image::Rgb([250, 250, 250])
                        },
                    );
                }
            }
            for y in (by + 55)..(by + 115) {
                for x in (bx + 45)..(bx + bw - 45) {
                    if (x + y) % 5 == 0 {
                        img.put_pixel(x, y, image::Rgb([18, 18, 18]));
                    }
                }
            }
            gs.push(DialogueGroup {
                id: format!("bubble-{:03}", i + 1),
                text: "ARE YOU SURE ABOUT THIS PLAN?".into(),
                translation: "APA KAMU YAKIN DENGAN RENCANA INI?".into(),
                bbox: BBox::new((bx + 42) as i32, (by + 52) as i32, (bw - 84) as i32, 66),
                region_ids: vec![format!("ocr-{i}")],
                region_bboxes: vec![BBox::new((bx + 42) as i32, (by + 52) as i32, (bw - 84) as i32, 66)],
                confidence: 0.97,
                is_promo: false,
                is_sfx: false,
            });
        }
        (img, gs)
    };

    // Optional: attach real Indonesian translations from a production `translations.json` by bbox overlap
    if let Some(tl_path) = translations_path {
        let raw = std::fs::read_to_string(tl_path)?;
        let val: serde_json::Value = serde_json::from_str(&raw)?;
        if let Some(arr) = val.get("groups").and_then(|v| v.as_array()) {
            for g in &mut groups {
                let mut best: Option<(f64, String)> = None;
                for item in arr {
                    let Some(bb) = item.get("bbox").and_then(|v| serde_json::from_value::<BBox>(v.clone()).ok()) else {
                        continue;
                    };
                    let Some(tl) = item.get("translation").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let score = g.bbox.iou(&bb).max(g.bbox.containment(&bb) * 0.8);
                    if score > 0.15 && best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                        best = Some((score, tl.to_string()));
                    }
                }
                if let Some((_, tl)) = best {
                    g.translation = tl;
                }
            }
        }
    }

    let t_total = Instant::now();
    let t0 = Instant::now();
    let smap = analyze_surfaces(&img, &groups);
    let d_surf = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    let (cleaned, _mask, rem) =
        runtime
            .clean
            .clean_page_with_text_mask(&img, &groups, &smap, neural_mask_opt.as_ref())?;
    let d_clean = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    let (mut ts_img, ts_rep) = runtime.typeset.typeset_page(&cleaned, &img, &groups, &smap, &rem)?;
    let d_typeset = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    let mut brand_report = comic_branding::BrandingReplaceReport::default();
    if let Some(ref ocr_res) = ocr_opt {
        let banner_path = runtime.cfg.root_dir.join("assets/branding/banner.png");
        let logo_cfg = LogoStampConfig::from(&runtime.cfg);
        let mut inpaint_cb = |im: &mut image::RgbImage, rect: BBox, bounds: BBox| {
            runtime
                .clean
                .inpaint_rect_within_bounds(im, rect, bounds)
                .unwrap_or(false)
        };
        brand_report = comic_branding::apply_full_page_branding_with_inpaint(
            &mut ts_img,
            ocr_res,
            &logo_cfg,
            &banner_path,
            Some(&mut inpaint_cb),
        );
    } else {
        let _ = stamp_logo_in_memory(&mut ts_img, &LogoStampConfig::from(&runtime.cfg));
    }
    let d_brand = t0.elapsed().as_secs_f64() * 1000.0;

    if let Some(out_path) = save_output {
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        ts_img.save(out_path)?;
    }

    let t0 = Instant::now();
    let webp_bytes = encode_webp_bytes(&ts_img, 92.0)?;
    let d_webp = t0.elapsed().as_secs_f64() * 1000.0;

    let snap = SystemSnapshot::capture();
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "dimensions": [img.width(), img.height()],
            "output_dimensions": [ts_img.width(), ts_img.height()],
            "branding": {
                "intro_replaced": brand_report.intro_replaced,
                "outro_replaced": brand_report.outro_replaced,
                "crop_top": brand_report.crop_top,
                "crop_bottom": brand_report.crop_bottom,
                "pills_replaced": brand_report.pills_replaced,
                "visual_logos_replaced": brand_report.visual_logos_replaced,
            },
            "groups": groups.len(),
            "translated_groups": groups.iter().filter(|g| !g.translation.is_empty()).count(),
            "typeset_ok": ts_rep.results.iter().filter(|r| r.status == "TYPESET").count(),
            "lama_batches": rem.lama_batches,
            "removal_mode": rem.mode,
            "outside_mask_changed_pixels": rem.outside_mask_changed_pixels,
            "timings_ms": {
                "ocr_onnx": (d_ocr_ms * 10.0).round() / 10.0,
                "surface_analysis": (d_surf * 10.0).round() / 10.0,
                "clean_removal": (d_clean * 10.0).round() / 10.0,
                "typeset_v5": (d_typeset * 10.0).round() / 10.0,
                "branding_logo": (d_brand * 10.0).round() / 10.0,
                "webp_encode": (d_webp * 10.0).round() / 10.0,
                "total_with_ocr": ((d_ocr_ms + t_total.elapsed().as_secs_f64() * 1000.0) * 10.0).round() / 10.0,
            },
            "webp_size_kb": webp_bytes.len() / 1024,
            "process_rss_mb": (snap.process_rss_mb * 10.0).round() / 10.0,
        }))?
    );
    Ok(())
}
