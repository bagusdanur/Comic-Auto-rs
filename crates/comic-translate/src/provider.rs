use crate::memory::{
    ChapterContext, CharacterRelation, ComicMemory, INDONESIAN_SYSTEM_RULES,
    postprocess_indonesian,
};
use crate::vision::{
    DEFAULT_VISION_MODEL, build_kinship_scene_crops, find_kinship_group_indices,
    parse_vision_hints_json,
};
use anyhow::{Context, Result, anyhow};
use comic_core::{AppConfig, DialogueGroup, TranslationResult};
use image::RgbImage;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::{info, warn};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChapterMemoryUpdate {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub terminology: HashMap<String, String>,
    #[serde(default)]
    pub relationships: Vec<CharacterRelation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    NineRouter,
    DeepSeek,
    Gemini,
    OpenAiCompatible,
}

impl ProviderKind {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "deepseek" => Self::DeepSeek,
            "gemini" => Self::Gemini,
            "openai-compatible" | "openai" => Self::OpenAiCompatible,
            _ => Self::NineRouter,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NineRouter => "9router",
            Self::DeepSeek => "deepseek",
            Self::Gemini => "gemini",
            Self::OpenAiCompatible => "openai-compatible",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationRequestItem {
    pub id: String,
    pub text: String,
}

pub struct TranslationClient {
    http: Client,
    cfg: AppConfig,
}

impl TranslationClient {
    pub fn new(cfg: AppConfig) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self { http, cfg })
    }

    /// Lightweight best-effort Vision Context analyzer for kinship disambiguation (Kakak vs Adik).
    /// ONLY runs on pages that contain kinship/addressing words (Brother/Sister/Hyung/Oppa/Unnie/etc.).
    /// Sends at most 2 compact annotated JPEG crops (<=720px wide) to `vision_model` via 9Router
    /// with a strict 18s timeout; returns empty map on any failure so translation never blocks.
    pub async fn analyze_kinship_speakers(
        &self,
        source_img: &RgbImage,
        groups: &[DialogueGroup],
        memory: &ComicMemory,
        vision_model_override: Option<&str>,
    ) -> HashMap<String, String> {
        if find_kinship_group_indices(groups).is_empty() {
            return HashMap::new();
        }
        let crops = build_kinship_scene_crops(source_img, groups, 2);
        if crops.is_empty() {
            return HashMap::new();
        }

        let model = vision_model_override
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_VISION_MODEL);
        let base = self.cfg.ninerouter_base_url.trim_end_matches('/');
        let url = format!("{base}/chat/completions");

        let known_rels = if memory.relationships.is_empty() {
            "None yet".to_string()
        } else {
            memory
                .relationships
                .iter()
                .take(12)
                .map(|r| format!("{} -> {} ({}, call_as={})", r.speaker, r.target, r.relation, r.call_as))
                .collect::<Vec<_>>()
                .join("; ")
        };

        let mut merged_hints = HashMap::new();
        for crop in crops {
            let mut bubble_list = String::new();
            for (tag, id, txt, is_target) in &crop.items {
                let marker = if *is_target { " [KINSHIP TARGET]" } else { "" };
                bubble_list.push_str(&format!("#{tag} ({id}){marker}: \"{txt}\"\n"));
            }
            let prompt_text = format!(
                "You are assisting an Indonesian comic translator to avoid swapping Kakak (older sibling) vs Adik (younger sibling).\n\
                 Look at the numbered speech bubbles (#1, #2, ...) and their tails pointing to characters in this comic panel.\n\
                 Known comic relationships: {known_rels}\n\n\
                 Bubbles in this panel:\n{bubble_list}\n\
                 For each [KINSHIP TARGET] bubble, inspect who is speaking (gender, relative age: younger/older/child/adult) and who they address.\n\
                 Reply ONLY valid JSON with no extra text:\n\
                 {{\"hints\":[{{\"id\":\"bubble-xxx\",\"speaker\":\"...\",\"listener\":\"...\",\"kinship_note\":\"Speaker is younger -> translate Brother as Kakak/Kak (or older -> Adik)\"}}]}}"
            );

            let body = json!({
                "model": model,
                "temperature": 0.1,
                "max_tokens": 350,
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            { "type": "text", "text": prompt_text },
                            { "type": "image_url", "image_url": { "url": crop.data_uri } }
                        ]
                    }
                ]
            });

            let mut req = self.http.post(&url).timeout(Duration::from_secs(18)).json(&body);
            if !self.cfg.ninerouter_api_key.is_empty() {
                req = req.bearer_auth(&self.cfg.ninerouter_api_key);
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(val) = resp.json::<Value>().await {
                        let content = val
                            .pointer("/choices/0/message/content")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let parsed = parse_vision_hints_json(content);
                        if !parsed.is_empty() {
                            info!(model = %model, count = parsed.len(), "Vision speaker context resolved kinship hints");
                            merged_hints.extend(parsed);
                        }
                    }
                }
                Ok(resp) => {
                    warn!(model = %model, status = %resp.status(), "Vision speaker context skipped (HTTP error)");
                }
                Err(e) => {
                    warn!(model = %model, error = %e, "Vision speaker context skipped (request error)");
                }
            }
        }
        merged_hints
    }

    /// Translate dialogue groups in chunks with full fallback chain, exponential backoff on 429/5xx,
    /// and chapter context continuity across every chunk.
    pub async fn translate_groups(
        &self,
        groups: &mut [DialogueGroup],
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_models_override: Option<&[String]>,
        glossary: &HashMap<String, String>,
        memory: &ComicMemory,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
    ) -> Result<TranslationResult> {
        self.translate_groups_with_vision(
            groups,
            provider,
            model_override,
            fallback_models_override,
            glossary,
            memory,
            chapter_context,
            chapter_label,
            None,
        )
        .await
    }

    /// Same as `translate_groups`, injecting optional visual speaker context hints for kinship bubbles.
    #[allow(clippy::too_many_arguments)]
    pub async fn translate_groups_with_vision(
        &self,
        groups: &mut [DialogueGroup],
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_models_override: Option<&[String]>,
        glossary: &HashMap<String, String>,
        memory: &ComicMemory,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
        vision_hints: Option<&HashMap<String, String>>,
    ) -> Result<TranslationResult> {
        self.translate_groups_with_vision_and_lang(
            groups,
            provider,
            model_override,
            fallback_models_override,
            glossary,
            memory,
            chapter_context,
            chapter_label,
            vision_hints,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn translate_groups_with_vision_and_lang(
        &self,
        groups: &mut [DialogueGroup],
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_models_override: Option<&[String]>,
        glossary: &HashMap<String, String>,
        memory: &ComicMemory,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
        vision_hints: Option<&HashMap<String, String>>,
        source_language: Option<&str>,
    ) -> Result<TranslationResult> {
        self.translate_groups_full(
            groups,
            provider,
            model_override,
            fallback_models_override,
            glossary,
            memory,
            chapter_context,
            chapter_label,
            vision_hints,
            source_language,
            None,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn translate_groups_full(
        &self,
        groups: &mut [DialogueGroup],
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_models_override: Option<&[String]>,
        glossary: &HashMap<String, String>,
        memory: &ComicMemory,
        chapter_context: &mut ChapterContext,
        chapter_label: Option<&str>,
        vision_hints: Option<&HashMap<String, String>>,
        source_language: Option<&str>,
        enclosed_hints: Option<&HashMap<String, bool>>,
        enable_polish: bool,
    ) -> Result<TranslationResult> {
        let started = Instant::now();

        // Pre-filter tiny background signs/shelf micro-labels, transit boards, packaging, Korean SFX,
        // and standalone tilted/large phone-contact headers (e.g. bare unpunctuated `서아`/`김서아` on a phone screen)
        // so original artwork & phone UI stay 100% crisp and untouched without wasting LLM calls.
        let mut bg_skipped = vec![false; groups.len()];
        for (idx, g) in groups.iter_mut().enumerate() {
            if g.is_promo || g.text.trim().is_empty() {
                continue;
            }
            let is_enclosed = enclosed_hints
                .and_then(|m| m.get(&g.id).copied())
                .unwrap_or(false);
            let avg_line_h = group_avg_line_h(g);
            if should_skip_background_artwork(&g.text, g.bbox.height, avg_line_h, is_enclosed)
                || is_standalone_phone_contact_name(
                    &g.text,
                    avg_line_h,
                    is_enclosed,
                    glossary,
                    memory,
                )
            {
                g.is_sfx = true;
                bg_skipped[idx] = true;
            }
        }

        let translatable: Vec<(usize, String, String)> = groups
            .iter()
            .enumerate()
            .filter(|(idx, g)| {
                let is_enclosed = enclosed_hints
                    .and_then(|m| m.get(&g.id).copied())
                    .unwrap_or(false);
                !bg_skipped[*idx]
                    && !g.is_promo
                    && !g.text.trim().is_empty()
                    && !should_skip_tiny_sfx(&g.text, g.is_sfx && !is_enclosed)
            })
            .map(|(idx, g)| (idx, g.id.clone(), g.text.clone()))
            .collect();

        if translatable.is_empty() {
            return Ok(TranslationResult {
                provider: provider.as_str().to_string(),
                model: model_override.unwrap_or(&self.cfg.ninerouter_model).to_string(),
                seconds: 0.0,
                groups: groups.to_vec(),
            });
        }

        let chunk_size = if provider == ProviderKind::NineRouter {
            self.cfg.ninerouter_chunk_size.max(1)
        } else {
            translatable.len().max(1)
        };

        let mut used_model = String::new();
        for chunk in translatable.chunks(chunk_size) {
            let items: Vec<(String, String)> = chunk
                .iter()
                .map(|(_, id, text)| (id.clone(), text.clone()))
                .collect();
            let prompt = crate::memory::build_translation_prompt_full(
                &items,
                glossary,
                memory,
                chapter_context,
                chapter_label,
                vision_hints,
                source_language,
                enclosed_hints,
            );
            let (translated_map, model_used) = self
                .request_with_fallback(
                    provider,
                    model_override,
                    fallback_models_override,
                    &prompt,
                )
                .await?;
            used_model = model_used;

            let mut new_pairs = Vec::new();
            let mut retry_items: Vec<(usize, String, String)> = Vec::new();
            for (idx, id, src_text) in chunk {
                let is_enc = enclosed_hints
                    .and_then(|m| m.get(id).copied())
                    .unwrap_or(false);
                let avg_lh = group_avg_line_h(&groups[*idx]);
                let protected = is_protected_dialogue(src_text, groups[*idx].bbox.height, avg_lh, is_enc);
                let mut intentionally_skipped = false;
                if let Some(raw_tl) = translated_map.get(id) {
                    if is_skip_sentinel(raw_tl) {
                        if protected {
                            warn!(
                                id = %id,
                                text = %src_text,
                                is_enclosed = is_enc,
                                "LLM returned __SKIP__ for protected dialogue bubble; forcing retry"
                            );
                        } else {
                            groups[*idx].translation.clear();
                            groups[*idx].is_sfx = true;
                            intentionally_skipped = true;
                        }
                    } else {
                        let cleaned = postprocess_indonesian(raw_tl, memory);
                        if !cleaned.is_empty() {
                            groups[*idx].translation = cleaned;
                            groups[*idx].is_sfx = false;
                        }
                    }
                }
                if intentionally_skipped {
                    continue;
                }
                if translation_needs_retry(src_text, &groups[*idx].translation) {
                    retry_items.push((*idx, id.clone(), src_text.clone()));
                } else if !groups[*idx].translation.is_empty() {
                    new_pairs.push((src_text.clone(), groups[*idx].translation.clone()));
                }
            }

            if !retry_items.is_empty() {
                warn!(
                    count = retry_items.len(),
                    ids = ?retry_items.iter().map(|(_, id, _)| id.as_str()).collect::<Vec<_>>(),
                    "Post-translation QC detected empty/untranslated bubbles; retrying once"
                );
                let retry_payload: Vec<(String, String)> = retry_items
                    .iter()
                    .map(|(_, id, text)| (id.clone(), text.clone()))
                    .collect();
                let base_retry_prompt = crate::memory::build_translation_prompt_full(
                    &retry_payload,
                    glossary,
                    memory,
                    chapter_context,
                    chapter_label,
                    vision_hints,
                    source_language,
                    enclosed_hints,
                );
                let retry_prompt = format!(
                    "PERBAIKAN QC BAHASA (WAJIB): Bubble berikut gagal diterjemahkan (kosong, masih mengandung huruf bahasa sumber, atau keliru di-skip). \
                     WAJIB terjemahkan SETIAP dialog ke Bahasa Indonesia alami (termasuk ucapan singkat 1 suku kata seperti '왜.' => 'Kenapa?', '자.' => 'Nah.', '응' => 'Iya.', '뭐,' => '...Yah,', '짝!' => 'Kyaa!', dan kalimat dialog yang punya 1 huruf typo OCR seperti '처의' => '처음'). \
                     DILARANG mengembalikan \"__SKIP__\" untuk dialog dalam balon bicara; kembalikan \"__SKIP__\" HANYA jika benar-benar nama kontak HP berdiri sendiri / papan jalan / kemasan / SFX latar!\n\n{base_retry_prompt}"
                );
                if let Ok((retry_map, retry_model)) = self
                    .request_with_fallback(
                        provider,
                        model_override,
                        fallback_models_override,
                        &retry_prompt,
                    )
                    .await
                {
                    used_model = retry_model;
                    for (idx, id, src_text) in &retry_items {
                        let is_enc = enclosed_hints
                            .and_then(|m| m.get(id).copied())
                            .unwrap_or(false);
                        let avg_lh = group_avg_line_h(&groups[*idx]);
                        let protected =
                            is_protected_dialogue(src_text, groups[*idx].bbox.height, avg_lh, is_enc);
                        if let Some(raw_tl) = retry_map.get(id) {
                            if is_skip_sentinel(raw_tl) {
                                if !protected {
                                    groups[*idx].translation.clear();
                                    groups[*idx].is_sfx = true;
                                }
                            } else {
                                let cleaned = postprocess_indonesian(raw_tl, memory);
                                if !cleaned.is_empty() && !contains_source_cjk_script(&cleaned) {
                                    groups[*idx].translation = cleaned.clone();
                                    groups[*idx].is_sfx = false;
                                    new_pairs.push((src_text.clone(), cleaned));
                                }
                            }
                        }
                    }
                }
            }
            chapter_context.push_pairs(new_pairs);
        }

        // Fast 1-call page-level Indonesian copyeditor polish pass:
        // Turns stiff/literal phrasing into natural Indonesian comic rhythm, fixes KBBI typos,
        // and catches any remaining standalone phone UI / street signs (`__SKIP__`).
        if enable_polish {
            let polish_candidates: Vec<(usize, String, String, String, bool)> = groups
                .iter()
                .enumerate()
                .filter(|(_, g)| !g.is_promo && !g.translation.trim().is_empty())
                .map(|(idx, g)| {
                    let enc = enclosed_hints
                        .and_then(|m| m.get(&g.id).copied())
                        .unwrap_or(true);
                    (idx, g.id.clone(), g.text.clone(), g.translation.clone(), enc)
                })
                .collect();
            if polish_candidates.len() >= 2 {
                if let Err(err) = self
                    .polish_page_indonesian(
                        groups,
                        &polish_candidates,
                        provider,
                        model_override,
                        fallback_models_override,
                        glossary,
                        memory,
                    )
                    .await
                {
                    warn!(error = %err, "Optional Indonesian polish pass skipped; keeping draft translation");
                }
            }
        }

        // Final English/Latin no-op guard: if source is already Latin (not Korean/Japanese/Chinese)
        // and the translated Indonesian text has identical letters/digits (e.g. "Kim Seo-ah" -> "Kim Seo-ah",
        // "Seo-ah" -> "Seo-ah", "OK" -> "OK", "Haha" -> "Haha"), clear translation so the original crisp
        // artwork/phone UI is preserved untouched without unnecessary erasure & redraw.
        for g in groups.iter_mut() {
            if !g.is_promo
                && !g.translation.trim().is_empty()
                && is_identical_latin_output(&g.text, &g.translation)
            {
                g.translation.clear();
                g.is_sfx = true;
            }
        }

        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        Ok(TranslationResult {
            provider: provider.as_str().to_string(),
            model: used_model,
            seconds,
            groups: groups.to_vec(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn polish_page_indonesian(
        &self,
        groups: &mut [DialogueGroup],
        candidates: &[(usize, String, String, String, bool)],
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_models_override: Option<&[String]>,
        glossary: &HashMap<String, String>,
        memory: &ComicMemory,
    ) -> Result<()> {
        let mut terms_block = String::new();
        for (k, v) in glossary.iter().chain(memory.terminology.iter()).take(80) {
            terms_block.push_str(&format!("- {k} => {v}\n"));
        }
        let payload: Vec<Value> = candidates
            .iter()
            .map(|(_, id, src, draft, enc)| {
                json!({
                    "id": id,
                    "context": if *enc { "speech_bubble" } else { "floating_or_ui" },
                    "source": src,
                    "draft": draft
                })
            })
            .collect();
        let prompt = format!(
            "Kamu adalah EDITOR BAHASA INDONESIA senior untuk Webtoon/Manhwa Ryukomik.\n\
             Tugasmu memoles draf terjemahan berikut agar:\n\
             1. Terasa 100% luwes, alami, dan hidup seperti percakapan pembaca Webtoon Indonesia — ubah kata kaku/baku jadi santai alami ('ponsel'->'HP', 'Sedang apa?'->'Lagi ngapain?', 'kerja paruh waktu'/'Alba'->'kerja part-time'/'shift', 'Sepertinya'->'Kayaknya', 'Sampai jumpa besok'->'Ketemu besok', 'dahi'->'jidat', 'Sesemarak ini'->'Semencolok/Semenawan ini').\n\
             2. Perbaiki semua typo & ejaan KBBI ('jitikan'->'jitakan', 'merubah'->'mengubah', 'memperdulikan'->'memedulikan'), dan pastikan 2 balon berurutan yang memecah 1 kata/seruan bersambung alami (misal `아잇 깜..` + `짝이야.!!` = `깜짝이야!!` -> `'Aduh, bikin...'` + `'kaget aja!!'`, BUKAN `'Bercanda!!'`).\n\
             3. JANGAN pernah mengubah nama karakter dari glosarium, JANGAN membalik makna, dan JANGAN menukar Kakak/Adik.\n\
             4. Kembalikan \"__SKIP__\" HANYA jika item benar-benar BUKAN dialog yang perlu diubah (nama Latin/Inggris di layar HP yang ejaannya sudah sama persis, poster dinding, papan jalan/halte, kemasan snack, kredit pembuat, atau SFX latar). Untuk nama kontak dalam huruf Korea/Jepang/Mandarin (misal '서아'->'Seo-ah', '김서아'->'Kim Seo-ah') TETAP terjemahkan/romanisasi akurat agar pembaca Indonesia bisa membacanya! DILARANG KERAS meng-skip kalimat dialog/pikiran asli walaupun ada 1 huruf typo OCR!\n\
             5. Jika draf sudah sangat alami, pertahankan apa adanya.\n\
             Glosarium wajib:\n{terms_block}\n\
             Balas HANYA JSON valid: {{\"translations\":[{{\"id\":\"...\",\"translation\":\"...\"}}]}}\n\n\
             Draf halaman:\n{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );

        let (polished_map, _) = self
            .request_with_fallback(
                provider,
                model_override,
                fallback_models_override,
                &prompt,
            )
            .await?;

        let mut edited = 0usize;
        for (idx, id, src, orig_draft, is_enc) in candidates {
            if let Some(raw_polished) = polished_map.get(id) {
                if is_skip_sentinel(raw_polished) {
                    let avg_lh = group_avg_line_h(&groups[*idx]);
                    if is_protected_dialogue(src, groups[*idx].bbox.height, avg_lh, *is_enc) {
                        warn!(
                            id = %id,
                            src = %src,
                            "Polish pass attempted to __SKIP__ protected dialogue; keeping draft"
                        );
                    } else {
                        groups[*idx].translation.clear();
                        groups[*idx].is_sfx = true;
                        edited += 1;
                    }
                } else {
                    let cleaned = postprocess_indonesian(raw_polished, memory);
                    if !cleaned.is_empty() && !contains_source_cjk_script(&cleaned) {
                        if cleaned != *orig_draft {
                            edited += 1;
                        }
                        groups[*idx].translation = cleaned;
                    }
                }
            }
        }
        info!(total = candidates.len(), edited, "Polished Indonesian page dialogue");
        Ok(())
    }

    /// Lightweight post-chapter memory extractor: analyzes translated chapter dialogue
    /// to learn new proper names/skills, directed character relationships (Kakak/Adik/panggilan),
    /// and a concise 1-2 sentence chapter continuity summary for subsequent chapters.
    pub async fn extract_chapter_memory_update(
        &self,
        comic_title: &str,
        chapter_label: &str,
        dialogue_pairs: &[(String, String)],
        existing: &ComicMemory,
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_models_override: Option<&[String]>,
    ) -> Result<ChapterMemoryUpdate> {
        if dialogue_pairs.is_empty() {
            return Ok(ChapterMemoryUpdate::default());
        }
        let mut lines = String::new();
        for (src, tl) in dialogue_pairs.iter().take(70) {
            lines.push_str(&format!("- {src} => {tl}\n"));
        }
        let existing_rels = serde_json::to_string(&existing.relationships).unwrap_or_else(|_| "[]".into());
        let user_prompt = format!(
            "Komik: {comic_title} | Chapter: {chapter_label}\n\
             Relasi yang sudah ada (jangan dibalik): {existing_rels}\n\n\
             Dari dialog chapter berikut, ekstrak secara akurat:\n\
             1. `summary`: ringkasan 1-2 kalimat bahasa Indonesia tentang kejadian penting di chapter ini.\n\
             2. `terminology`: objek JSON `{{\"Istilah/Nama Asli\": \"Terjemahan Baku\"}}` HANYA untuk nama karakter utama (sertakan bentuk aksara asli jika RAW Korea/Jepang/China, misal `{{\"주인\": \"Ju-in\", \"서주인\": \"Seo Ju-in\", \"김서아\": \"Kim Seo-ah\"}}`), jurus, sekte, atau tempat penting dalam cerita ini (maks 8). DILARANG memasukkan watermark/domain scanlator (seperti RINKO, NYXSCANS, OTL.moe, MistScans, ThunderScans), judul promo komik lain, SFX, atau teks OCR typo/rusak.\n\
             3. `relationships`: array objek `{{\"speaker\":\"...\",\"target\":\"...\",\"relation\":\"kakak laki-laki/adik perempuan/senior/guru/dll\",\"call_as\":\"Kak/Adik/Tuan/Senior\",\"self_pronoun\":\"aku/saya\",\"target_pronoun\":\"kau/Kakak\",\"notes\":\"...\"}}` HANYA jika hubungan kakak/adik/senioritas jelas terbukti dari dialog (jangan menebak!).\n\
             Balas HANYA JSON valid: {{\"summary\":\"...\",\"terminology\":{{}},\"relationships\":[]}}\n\n\
             Dialog:\n{lines}"
        );

        let models: Vec<String> = match provider {
            ProviderKind::NineRouter => {
                let mut list = vec![model_override
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.cfg.ninerouter_model)
                    .to_string()];
                let fallbacks = fallback_models_override.unwrap_or(&self.cfg.ninerouter_fallback_models);
                for fb in fallbacks {
                    if !fb.is_empty() && !list.contains(fb) {
                        list.push(fb.clone());
                    }
                }
                list
            }
            ProviderKind::DeepSeek => vec![model_override
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.cfg.deepseek_model)
                .to_string()],
            ProviderKind::Gemini => vec![model_override
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.cfg.gemini_model)
                .to_string()],
            ProviderKind::OpenAiCompatible => vec![model_override
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.cfg.openai_compat_model)
                .to_string()],
        };

        let mut last_err = anyhow!("no models available for memory extraction");
        for model in models.iter().take(2) {
            match self.call_single_model(provider, model, &user_prompt).await {
                Ok(raw) => {
                    if let Ok(parsed) = parse_memory_update_json(&raw) {
                        return Ok(parsed);
                    }
                }
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// Health-check a specific 9Router model (backs `POST /api/settings/test-translator`).
    pub async fn test_ninerouter_model(&self, model: &str) -> Result<()> {
        let base = self.cfg.ninerouter_base_url.trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        let mut req = self.http.post(&url).json(&json!({
            "model": model,
            "messages": [{"role": "user", "content": "Balas tepat dengan JSON: {\"ok\":true}"}],
            "temperature": 0,
            "response_format": {"type": "json_object"}
        }));
        if !self.cfg.ninerouter_api_key.is_empty() {
            req = req.bearer_auth(&self.cfg.ninerouter_api_key);
        }
        let resp = req.timeout(Duration::from_secs(45)).send().await?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!(
                "9router {}: {}",
                status.as_u16(),
                body.chars().take(300).collect::<String>()
            ));
        }
        Ok(())
    }

    async fn request_with_fallback(
        &self,
        provider: ProviderKind,
        model_override: Option<&str>,
        fallback_override: Option<&[String]>,
        user_prompt: &str,
    ) -> Result<(HashMap<String, String>, String)> {
        let models: Vec<String> = match provider {
            ProviderKind::NineRouter => {
                let mut list = vec![model_override
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.cfg.ninerouter_model)
                    .to_string()];
                let fallbacks = fallback_override.unwrap_or(&self.cfg.ninerouter_fallback_models);
                for fb in fallbacks {
                    if !fb.is_empty() && !list.contains(fb) {
                        list.push(fb.clone());
                    }
                }
                list
            }
            ProviderKind::DeepSeek => vec![model_override
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.cfg.deepseek_model)
                .to_string()],
            ProviderKind::Gemini => vec![model_override
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.cfg.gemini_model)
                .to_string()],
            ProviderKind::OpenAiCompatible => vec![model_override
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.cfg.openai_compat_model)
                .to_string()],
        };

        let mut last_error = anyhow!("no translation models configured");
        for model in &models {
            // Up to 4 attempts per model with exponential backoff on 429/5xx
            for attempt in 1..=4u32 {
                match self.call_single_model(provider, model, user_prompt).await {
                    Ok(raw_text) => match parse_translation_json(&raw_text) {
                        Ok(map) if !map.is_empty() => {
                            info!(provider = provider.as_str(), model, count = map.len(), "Translated chunk");
                            return Ok((map, model.clone()));
                        }
                        Ok(_) => {
                            last_error = anyhow!("model {model} returned empty translations JSON");
                        }
                        Err(err) => {
                            last_error = anyhow!("model {model} invalid JSON: {err}");
                        }
                    },
                    Err(err) => {
                        let msg = err.to_string();
                        let transient = msg.contains("429")
                            || msg.contains("500")
                            || msg.contains("502")
                            || msg.contains("503")
                            || msg.contains("504")
                            || msg.to_ascii_lowercase().contains("timed out")
                            || msg.to_ascii_lowercase().contains("connection");
                        warn!(
                            provider = provider.as_str(),
                            model,
                            attempt,
                            transient,
                            error = %msg,
                            "Translation call failed"
                        );
                        last_error = err;
                        if !transient {
                            break;
                        }
                    }
                }
                if attempt < 4 {
                    let backoff_ms = 1200u64 * (1u64 << (attempt - 1));
                    tokio::time::sleep(Duration::from_millis(backoff_ms.min(12_000))).await;
                }
            }
        }
        Err(anyhow!(
            "Translation failed across {} model(s): {}",
            models.len(),
            last_error
        ))
    }

    async fn call_single_model(
        &self,
        provider: ProviderKind,
        model: &str,
        user_prompt: &str,
    ) -> Result<String> {
        match provider {
            ProviderKind::Gemini => {
                if self.cfg.gemini_api_key.is_empty() {
                    return Err(anyhow!("GEMINI_API_KEY is not configured"));
                }
                let url = format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={}",
                    self.cfg.gemini_api_key
                );
                let resp = self
                    .http
                    .post(&url)
                    .json(&json!({
                        "systemInstruction": {"parts": [{"text": INDONESIAN_SYSTEM_RULES}]},
                        "contents": [{"role": "user", "parts": [{"text": user_prompt}]}],
                        "generationConfig": {
                            "temperature": 0.35,
                            "responseMimeType": "application/json"
                        }
                    }))
                    .send()
                    .await?;
                let status = resp.status();
                let body: Value = resp.json().await.context("failed to parse Gemini response")?;
                if !status.is_success() {
                    return Err(anyhow!("Gemini HTTP {}: {}", status.as_u16(), body));
                }
                let content = body["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .ok_or_else(|| anyhow!("Gemini response missing candidate text"))?;
                Ok(content.to_string())
            }
            ProviderKind::NineRouter | ProviderKind::DeepSeek | ProviderKind::OpenAiCompatible => {
                let (base, api_key) = match provider {
                    ProviderKind::NineRouter => {
                        (&self.cfg.ninerouter_base_url, &self.cfg.ninerouter_api_key)
                    }
                    ProviderKind::DeepSeek => {
                        (&self.cfg.deepseek_base_url, &self.cfg.deepseek_api_key)
                    }
                    ProviderKind::OpenAiCompatible => (
                        &self.cfg.openai_compat_base_url,
                        &self.cfg.openai_compat_api_key,
                    ),
                    ProviderKind::Gemini => unreachable!(),
                };
                let url = format!("{}/chat/completions", base.trim_end_matches('/'));
                let mut req = self.http.post(&url).json(&json!({
                    "model": model,
                    "temperature": 0.35,
                    "response_format": {"type": "json_object"},
                    "messages": [
                        {"role": "system", "content": INDONESIAN_SYSTEM_RULES},
                        {"role": "user", "content": user_prompt}
                    ]
                }));
                if !api_key.is_empty() {
                    req = req.bearer_auth(api_key);
                }
                let resp = req.send().await?;
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    return Err(anyhow!(
                        "{} HTTP {}: {}",
                        provider.as_str(),
                        status.as_u16(),
                        text.chars().take(300).collect::<String>()
                    ));
                }
                let body: Value = serde_json::from_str(&text)
                    .with_context(|| format!("non-JSON chat completion body: {}", &text[..text.len().min(200)]))?;
                let content = body["choices"][0]["message"]["content"]
                    .as_str()
                    .ok_or_else(|| anyhow!("chat completion missing choices[0].message.content"))?;
                Ok(content.to_string())
            }
        }
    }
}

/// Robustly extract `{id -> translation}` from LLM JSON output (handles code fences & variants).
pub fn parse_translation_json(raw: &str) -> Result<HashMap<String, String>> {
    let trimmed = raw.trim();
    let stripped = if trimmed.starts_with("```") {
        let without_open = trimmed
            .trim_start_matches("```json")
            .trim_start_matches("```JSON")
            .trim_start_matches("```");
        without_open.trim_end_matches("```").trim()
    } else {
        trimmed
    };

    let val: Value = serde_json::from_str(stripped).or_else(|_| -> Result<Value> {
        // Fallback: slice outermost `{ ... }`
        let start = stripped.find('{').ok_or_else(|| anyhow!("no JSON object found"))?;
        let end = stripped.rfind('}').ok_or_else(|| anyhow!("no closing brace found"))?;
        serde_json::from_str::<Value>(&stripped[start..=end]).map_err(anyhow::Error::from)
    })?;

    let mut map = HashMap::new();
    if let Some(arr) = val
        .get("translations")
        .or_else(|| val.get("items"))
        .or_else(|| val.get("groups"))
        .and_then(|v| v.as_array())
    {
        for entry in arr {
            if let (Some(id), Some(tl)) = (
                entry.get("id").and_then(|v| v.as_str()),
                entry
                    .get("translation")
                    .or_else(|| entry.get("text"))
                    .and_then(|v| v.as_str()),
            ) {
                map.insert(id.to_string(), tl.to_string());
            }
        }
    } else if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_string());
            }
        }
    }
    Ok(map)
}

fn parse_memory_update_json(raw: &str) -> Result<ChapterMemoryUpdate> {
    let trimmed = raw.trim();
    let stripped = if trimmed.starts_with("```") {
        let without_open = trimmed
            .trim_start_matches("```json")
            .trim_start_matches("```JSON")
            .trim_start_matches("```");
        without_open.trim_end_matches("```").trim()
    } else {
        trimmed
    };
    let slice = match (stripped.find('{'), stripped.rfind('}')) {
        (Some(s), Some(e)) if e >= s => &stripped[s..=e],
        _ => stripped,
    };
    let parsed: ChapterMemoryUpdate = serde_json::from_str(slice)?;
    Ok(parsed)
}

/// Returns `true` when the LLM intentionally returned a skip sentinel (`__SKIP__`, `[SKIP]`, `SKIP`)
/// for non-dialogue phone UI, contact headers, street signs, product packaging, or decorative SFX.
pub fn is_skip_sentinel(raw: &str) -> bool {
    let t = raw.trim().to_ascii_uppercase();
    matches!(t.as_str(), "__SKIP__" | "[SKIP]" | "SKIP" | "(SKIP)")
}

fn group_avg_line_h(g: &DialogueGroup) -> f32 {
    if !g.region_bboxes.is_empty() {
        g.region_bboxes.iter().map(|b| b.height).sum::<i32>() as f32 / g.region_bboxes.len() as f32
    } else {
        g.bbox.height as f32
    }
}

/// Deterministic detector for standalone Latin phone-screen contact headers / nametags
/// (e.g. `Seo-ah`, `Kim Seo-ah` on an English RAW phone screen).
/// For Korean/Japanese/Chinese RAWs (`contains_source_cjk_script == true`), we WANT phone contact
/// names accurately romanized (`서아` -> `Seo-ah`, `김서아` -> `Kim Seo-ah`) so Indonesian readers
/// can read them; for English/Latin RAWs where the spelling is already identical, leave them untouched!
pub fn is_standalone_phone_contact_name(
    text: &str,
    avg_line_h: f32,
    is_enclosed: bool,
    glossary: &HashMap<String, String>,
    memory: &ComicMemory,
) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || contains_source_cjk_script(trimmed) {
        return false;
    }
    let has_punct = trimmed
        .chars()
        .any(|c| matches!(c, '?' | '!' | '.' | ',' | '~' | '…' | ':' | ';'));
    if has_punct {
        return false;
    }
    let word_count = trimmed.split_whitespace().count();
    if !(1..=3).contains(&word_count) {
        return false;
    }
    let is_known_term = glossary.keys().any(|k| k.eq_ignore_ascii_case(trimmed))
        || glossary.values().any(|v| v.eq_ignore_ascii_case(trimmed))
        || memory
            .terminology
            .keys()
            .any(|k| k.eq_ignore_ascii_case(trimmed))
        || memory
            .terminology
            .values()
            .any(|v| v.eq_ignore_ascii_case(trimmed));
    if !is_known_term {
        return false;
    }
    !is_enclosed || avg_line_h >= 40.0
}

/// Returns `true` when source text is already Latin/ASCII (not Korean/Japanese/Chinese) and the
/// translated Indonesian output has identical letters/digits (ignoring case, spaces, hyphens,
/// punctuation) or only a 1-char OCR visual-confusion / clipped-edge typo on an unchanged Latin
/// name/shout (e.g. `"JAEWOO!"` -> `"JAE-WOO!"`, `"TAEWOO!"` -> `"Jae-woo!"`,
/// `"JAEWO..! HAN JAEWOO..!!"` -> `"Jae-woo...! Han Jae-woo...!!"`).
pub fn is_identical_latin_output(src: &str, tl: &str) -> bool {
    comic_core::is_identical_latin_text(src, tl)
}

/// Returns `true` when a group is clearly real comic dialogue/thought that MUST NOT be silently
/// dropped if an LLM over-aggressively emits `"__SKIP__"` (e.g. a multi-word speech bubble with
/// a 1-char OCR typo like `나 받기만 했지 주는 건 이번이 처의`, or a 1-syllable reply inside an
/// enclosed speech bubble like `짝!`, `뭐,`, `왜.`, `자.`).
/// Still allows `"__SKIP__"` for standalone phone contact names (`서아`, `김서아`), tiny shelf/sign
/// labels, packaging, or decorative SFX outside speech bubbles.
pub fn is_protected_dialogue(
    text: &str,
    bbox_h: i32,
    avg_line_h: f32,
    is_enclosed: bool,
) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || should_skip_background_artwork(trimmed, bbox_h, avg_line_h, is_enclosed)
    {
        return false;
    }
    let has_dialogue_punct = trimmed
        .chars()
        .any(|c| matches!(c, '?' | '!' | ',' | '.' | '…' | '~'));
    let substantive_chars = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
    let word_count = trimmed.split_whitespace().count();

    // Never protect tiny <= 20px micro-labels (cigarette warnings, shelf tags, small store signs)
    if bbox_h <= 20 && avg_line_h <= 20.0 && !has_dialogue_punct {
        return false;
    }

    // Never protect standalone 1-token short proper names / phone contact headers (`서아`, `김서아`, `KIM SEO-AH`)
    // that have no sentence punctuation and no spaces (unless they carry dialogue punctuation like `짝!`, `뭐,`, `왜.`)
    if word_count == 1 && substantive_chars <= 4 && !has_dialogue_punct {
        return false;
    }

    // Enclosed speech bubbles with genuine dialogue height + punctuation or multi-word prose
    if is_enclosed && avg_line_h >= 24.0 && (has_dialogue_punct || word_count >= 2 || substantive_chars >= 5)
    {
        return true;
    }

    // Multi-word tall dialogue/thought sentences (e.g. `나 받기만 했지 주는 건 이번이 처의` = 6 words, 19 chars, 40px)
    // even if surface flood-fill missed enclosure on a connected multi-lobe bubble
    if avg_line_h >= 24.0 && word_count >= 3 && substantive_chars >= 8 {
        return true;
    }

    // Multi-line prose dialogue (e.g. 720px English speech bubbles with avg_line_h 18..22px, bbox_h >= 50)
    if bbox_h >= 48 && word_count >= 4 && substantive_chars >= 16 {
        return true;
    }

    false
}

/// Deterministic pre-filter for background artwork text:
/// 1. Skips ultra-tiny micro-labels (`bbox_h <= 16 && avg_line_h <= 16.0`, no `?`/`!`) EVEN when
///    enclosed in a tiny rectangular shelf/packaging box (e.g. `전자담`, `1544-9030`, `ECCE`).
/// 2. For non-enclosed regions (`is_enclosed == false`), skips tiny background signs, transit/bus
///    stop boards, packaging labels, creator credits, heavy numeric codes, and hand-drawn Korean
///    SFX sitting outside speech bubbles — while NEVER skipping multi-line dialogue prose.
pub fn should_skip_background_artwork(
    text: &str,
    bbox_h: i32,
    avg_line_h: f32,
    is_enclosed: bool,
) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let has_dialogue_punct = trimmed.contains('?') || trimmed.contains('!');
    // Ultra-tiny micro-labels inside shelf/packaging boxes (e.g. 11px `전자담`, 13px `1544-9030`, 10px `ECCE`)
    // are never readable comic dialogue on standard 720px+ pages.
    if bbox_h <= 16 && avg_line_h <= 16.0 && !has_dialogue_punct {
        return true;
    }
    if is_enclosed {
        return false;
    }
    let lc = trimmed.to_ascii_lowercase();
    let compact: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '!' | '.' | '~' | ',' | '-'))
        .collect();

    // 1. Hand-drawn Korean SFX / onomatopoeia sitting on artwork outside bubbles
    if matches!(
        compact.as_str(),
        "두근" | "두근두근" | "두" | "스윽" | "슥" | "타악" | "탁" | "저벅" | "저벽" | "저벽한원"
            | "후다닥" | "후다담" | "힐끔" | "흔들" | "흠들" | "번" | "정" | "숙" | "휴" | "휴수"
            | "터벅" | "터1억" | "까르르" | "쾅" | "퍽" | "짝" | "찰칵" | "삐빅" | "윙" | "웅성"
            | "달칵" | "철컥" | "덜컹" | "부르릉" | "수" | "팽평" | "감앞" | "세관앞" | "삼원은공"
    ) {
        return true;
    }

    // 2. Transit boards, street/building signs, posters, packaging, creator credits outside bubbles
    let is_bg_sign_or_pkg = trimmed.contains("정류소")
        || trimmed.contains("출입구")
        || trimmed.contains("구청역")
        || trimmed.contains("아파트")
        || trimmed.contains("금연상")
        || trimmed.contains("경찰은 항상")
        || trimmed.contains("계단에서")
        || trimmed.contains("최신고")
        || trimmed.contains("장터의")
        || (trimmed.contains("글/") && trimmed.contains("그림/"))
        || lc.contains("1544-")
        || lc.contains("id:")
        || lc.contains("12-345")
        || lc.contains("01-234")
        || lc.contains("potato chips")
        || lc.contains("dotate")
        || lc.contains("wine big sale")
        || lc.contains("big sale")
        || lc.contains("sali ")
        || lc.contains("office station")
        || lc.contains("tntrance")
        || lc.contains("entrance")
        || lc.contains("new fit")
        || lc.contains("ilvis")
        || lc.contains("brenue")
        || lc.contains("s bus")
        || lc.contains("비원2e")
        || lc.contains("건멸의하우스");
    if is_bg_sign_or_pkg {
        return true;
    }

    // 3. Heavy numeric/code strings (bus arrival displays, phone/station codes like `658 곤도작:4825,68,290`, `(D:12-35)`)
    let non_ws: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    let digit_count = non_ws.iter().filter(|c| c.is_ascii_digit()).count();
    if digit_count >= 3 && non_ws.len() >= 5 && (digit_count * 100 / non_ws.len()) >= 30 {
        return true;
    }

    // 4. Single-line tiny micro-labels outside speech bubbles (e.g. background signs/labels with
    //    bbox_h <= 26 & avg_line_h <= 22 & < 16 chars). Never skip multi-line 720px English
    //    dialogue bubbles OR genuine 1-line prose narration sentences (3+ words with `.` / `..`,
    //    like `...I LIKED THEM ALL.`)!
    let substantive_chars = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
    let word_count = trimmed.split_whitespace().count();
    let is_prose_sentence = word_count >= 3
        && (trimmed.ends_with('.') || trimmed.contains("..") || trimmed.contains('…'));
    if bbox_h <= 26
        && avg_line_h <= 22.0
        && !has_dialogue_punct
        && !is_prose_sentence
        && substantive_chars < 16
    {
        return true;
    }

    false
}

/// Returns `true` if `text` contains Korean Hangul, Japanese Kana, or CJK Hanzi/Kanji characters.
pub fn contains_source_cjk_script(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0xAC00..=0xD7A3 // Hangul Syllables
                | 0x3130..=0x318F // Hangul Compatibility Jamo
                | 0x3040..=0x30FF // Hiragana & Katakana
                | 0x4E00..=0x9FFF // CJK Unified Ideographs (Hanzi / Kanji)
        )
    })
}

/// Post-translation QC check: returns `true` when a translatable dialogue bubble returned empty,
/// still contains source Korean/Japanese/Chinese script, or echoed a multi-word English sentence
/// verbatim without translating it to Indonesian.
pub fn translation_needs_retry(src: &str, tl: &str) -> bool {
    let t = tl.trim();
    if t.is_empty() {
        return true;
    }
    if contains_source_cjk_script(t) {
        return true;
    }
    let s = src.trim();
    if s.len() >= 12 && s.eq_ignore_ascii_case(t) {
        let alpha_words = s
            .split_whitespace()
            .filter(|w| w.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2)
            .count();
        if alpha_words >= 3 {
            return true;
        }
    }
    false
}

/// Decide whether a short OCR fragment is pure tiny SFX / UI micro-label that should be skipped
/// BEFORE calling the LLM (saving tokens & latency while keeping original artwork intact).
/// Always preserves real short dialogue words (including 1-syllable Korean Hangul like `왜.`, `자.`,
/// `뭐`, `응`, `네`, 1-char Hanzi like `走`, `不`, English NO/YES/WHY/HUH/etc.) and anything with `?`.
pub fn should_skip_tiny_sfx(text: &str, is_sfx: bool) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('?') {
        return false;
    }
    let alnum: String = trimmed.chars().filter(|c| c.is_alphanumeric()).collect();
    if alnum.is_empty() {
        return true;
    }
    // Pure digits/symbols (e.g. "7 7", "1", "2026")
    if alnum.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let char_len = alnum.chars().count();
    let has_hangul_or_han = alnum.chars().any(|c| {
        matches!(
            c as u32,
            0xAC00..=0xD7A3 // Hangul Syllables (e.g. 왜, 자, 뭐, 응, 네, 아)
                | 0x4E00..=0x9FFF // CJK Hanzi / Kanji (e.g. 走, 停, 不, 嗯)
        )
    });
    // Single stray ASCII letter / Kana is noise, EXCEPT 1-syllable Korean Hangul & CJK Hanzi
    // which are real dialogue words (`왜.`, `자.`, `뭐`, `응`, `네`, `走`, `不`)!
    if char_len <= 1 && !has_hangul_or_han {
        return true;
    }
    // Short pure Japanese Kana SFX (<= 5 chars, no Kanji/Latin, e.g. ドキ, ザッ, ゴゴゴ, ドン)
    let is_kana = |c: char| matches!(c as u32, 0x3040..=0x30FF);
    if char_len <= 5 && alnum.chars().all(is_kana) {
        return true;
    }
    // Common short English/onomatopoeia SFX & UI micro-labels (single token)
    let lc = alnum.to_ascii_lowercase();
    if matches!(
        lc.as_str(),
        "rec" | "sfx" | "huff" | "gasp" | "sigh" | "thump" | "thud" | "tap" | "clack" | "click"
            | "bam" | "bang" | "boom" | "crack" | "whoosh" | "swoosh" | "swish" | "rustle"
            | "creak" | "drip" | "splash" | "slam" | "snap" | "pop" | "ding" | "ring" | "buzz"
            | "zzz" | "shh" | "shhh" | "tch" | "tsk" | "grr" | "brr" | "hmph" | "hmp" | "fwoosh"
            | "pant" | "gulp" | "sob" | "sniff" | "cough" | "phew"
    ) {
        return true;
    }
    // For tiny <=3 char fragments flagged `is_sfx`, skip unless it is a recognized short dialogue
    // word, an apostrophe contraction (`...IT'S`, `I'M`, `I'D`), or carries ellipsis (`..`/`…`).
    if is_sfx && char_len <= 3 && alnum.is_ascii() {
        let has_contraction_or_ellipsis =
            trimmed.contains('\'') || trimmed.contains('’') || trimmed.contains("..") || trimmed.contains('…');
        if has_contraction_or_ellipsis && char_len >= 2 {
            return false;
        }
        let keep_dialogue = matches!(
            lc.as_str(),
            "no" | "yes" | "ok" | "oh" | "ah" | "eh" | "uh" | "um" | "hi" | "hey" | "bye" | "why"
                | "who" | "how" | "now" | "me" | "you" | "he" | "she" | "we" | "us" | "it" | "my"
                | "go" | "run" | "die" | "end" | "mom" | "dad" | "sis" | "bro" | "sir" | "huh"
                | "wow" | "yay" | "ugh" | "ow" | "oof" | "all" | "not" | "too" | "bad" | "mad"
                | "and" | "but" | "so" | "or" | "yet" | "for" | "nor" | "yep" | "nah" | "hmm"
                | "uhm" | "out" | "off" | "one" | "two" | "did" | "can" | "was" | "are" | "had"
                | "its" | "im" | "id" | "ive" | "ill" | "hes" | "day" | "her" | "him" | "his"
                | "our" | "way" | "say" | "saw" | "see" | "let" | "get" | "got" | "try" | "ask"
                | "cry" | "far" | "big" | "old" | "new" | "sad" | "hot" | "fun" | "man" | "god"
                | "yah" | "heh" | "hah" | "erm" | "uhh" | "ahh" | "ohh"
        );
        return !keep_dialogue;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_and_plain_json_responses() {
        let fenced = "```json\n{\"translations\":[{\"id\":\"bubble-001\",\"translation\":\"Apa kamu serius?\"}]}\n```";
        let m = parse_translation_json(fenced).unwrap();
        assert_eq!(m.get("bubble-001").unwrap(), "Apa kamu serius?");

        let flat = "{\"bubble-002\":\"Jangan bergerak!\"}";
        let m2 = parse_translation_json(flat).unwrap();
        assert_eq!(m2.get("bubble-002").unwrap(), "Jangan bergerak!");
    }

    #[test]
    fn skips_tiny_sfx_and_keeps_short_real_dialogue() {
        assert!(should_skip_tiny_sfx("REC", true));
        assert!(should_skip_tiny_sfx("Huff", false));
        assert!(should_skip_tiny_sfx("OFe", true));
        assert!(should_skip_tiny_sfx("ドキッ", false));
        assert!(should_skip_tiny_sfx("7 7", true));
        assert!(should_skip_tiny_sfx("x", false));
        assert!(!should_skip_tiny_sfx("NO!", true));
        assert!(!should_skip_tiny_sfx("WHY?", true));
        assert!(!should_skip_tiny_sfx("AND...", true));
        assert!(!should_skip_tiny_sfx("BUT...", true));
        assert!(!should_skip_tiny_sfx("...IT'S", true));
        assert!(!should_skip_tiny_sfx("I'M", true));
        assert!(!should_skip_tiny_sfx("DAY,", true));
        assert!(!should_skip_tiny_sfx("Huff??", false));
        assert!(!should_skip_tiny_sfx("WAIT!", false));
        // 1-syllable Korean & CJK dialogue MUST NEVER be skipped
        assert!(!should_skip_tiny_sfx("왜.", false));
        assert!(!should_skip_tiny_sfx("자.", false));
        assert!(!should_skip_tiny_sfx("응", false));
        assert!(!should_skip_tiny_sfx("네.", false));
        assert!(!should_skip_tiny_sfx("走", false));
    }

    #[test]
    fn skips_background_signs_packaging_and_korean_sfx_outside_bubbles() {
        assert!(is_skip_sentinel("__SKIP__"));
        assert!(is_skip_sentinel(" [skip] "));
        assert!(!is_skip_sentinel("Kenapa?"));

        // Non-enclosed background signs, packaging, transit boards, & Korean SFX MUST be skipped
        assert!(should_skip_background_artwork("Potato Chips oris", 325, 45.0, false));
        assert!(should_skip_background_artwork("한원구청역", 43, 43.0, false));
        assert!(should_skip_background_artwork("경찰은 항상 여러분 결에 있습니다.", 55, 18.0, false));
        assert!(should_skip_background_artwork("출입구", 15, 15.0, false));
        assert!(should_skip_background_artwork("두근", 102, 102.0, false));
        assert!(should_skip_background_artwork("스윽", 95, 95.0, false));
        assert!(should_skip_background_artwork("658 곤도작:4825,68,290", 23, 23.0, false));
        assert!(should_skip_background_artwork("글/이용우 그림/조민호", 64, 32.0, false));

        // Real floating dialogue (tall) and enclosed speech bubbles MUST be kept
        assert!(!should_skip_background_artwork("뭐라는 거야.", 54, 54.0, false));
        assert!(!should_skip_background_artwork("아 싫이", 72, 72.0, false));
        assert!(!should_skip_background_artwork("왜.", 51, 51.0, true));
        assert!(!should_skip_background_artwork("두근", 40, 40.0, true));
        assert!(!should_skip_background_artwork("짝!", 58, 58.0, true));
        assert!(!should_skip_background_artwork("뭐,", 54, 54.0, true));
        assert!(!should_skip_background_artwork("나 받기만 했지 주는 건 이번이 처의", 108, 40.5, false));
        // 720px multi-line English speech bubble MUST NEVER be skipped
        assert!(!should_skip_background_artwork(
            "I THINK THIS ONE'S HAPPENING RIGHT IN OUR NEIGHBORHOOD.",
            68,
            18.0,
            false
        ));
        // 1-line narration sentence on translucent banner MUST NOT be skipped as micro-label
        assert!(!should_skip_background_artwork("..JI LIKED THEM ALL.", 20, 20.0, false));

        // Ultra-tiny shelf/packaging micro-labels (<= 16px) MUST be skipped even when enclosed
        assert!(should_skip_background_artwork("전자담", 11, 11.0, true));
        assert!(should_skip_background_artwork("1544-9030", 13, 13.0, true));
        assert!(should_skip_background_artwork("ECCE", 10, 10.0, true));

        // Protected dialogue guard: NEVER let LLM __SKIP__ wipe real dialogue bubbles
        assert!(is_protected_dialogue("나 받기만 했지 주는 건 이번이 처의", 108, 40.5, false));
        assert!(is_protected_dialogue("짝!", 58, 58.0, true));
        assert!(is_protected_dialogue("뭐,", 54, 54.0, true));
        assert!(is_protected_dialogue(
            "I THINK THIS ONE'S HAPPENING RIGHT IN OUR NEIGHBORHOOD.",
            68,
            18.0,
            false
        ));
        // Phone contact headers MUST remain skippable by LLM & caught deterministically
        assert!(!is_protected_dialogue("서아", 76, 76.0, false));
        assert!(!is_protected_dialogue("김서아", 101, 101.0, true));

        let mut mem = ComicMemory::default();
        mem.terminology.insert("서아".into(), "Seo-ah".into());
        mem.terminology.insert("김서아".into(), "Kim Seo-ah".into());
        let empty_glossary = HashMap::new();
        // Korean/CJK contact headers MUST be translated/romanized (NOT skipped)
        assert!(!is_standalone_phone_contact_name("서아", 76.0, true, &empty_glossary, &mem));
        assert!(!is_standalone_phone_contact_name("김서아", 101.0, true, &empty_glossary, &mem));
        // English/Latin contact headers whose letters are already Latin MUST be skipped
        assert!(is_standalone_phone_contact_name("Seo-ah", 45.0, true, &empty_glossary, &mem));
        assert!(is_standalone_phone_contact_name("Kim Seo-ah", 48.0, true, &empty_glossary, &mem));
        assert!(!is_standalone_phone_contact_name("Kim Seo-ah!", 45.0, true, &empty_glossary, &mem));
        // Identical Latin no-op guard (EN->ID same letters or 1-char stylized OCR misread = untouched)
        assert!(is_identical_latin_output("Kim Seo-ah", "Kim Seo-ah"));
        assert!(is_identical_latin_output("SEO-AH", "Seo-ah"));
        assert!(is_identical_latin_output("JAEWOO!", "JAE-WOO!"));
        assert!(is_identical_latin_output("TAEWOO!", "Jae-woo!"));
        assert!(is_identical_latin_output(
            "JAEWO..! HAN JAEWOO..!!",
            "Jae-woo...! Han Jae-woo...!!"
        ));
        assert!(is_identical_latin_output("OK!", "Ok."));
        assert!(!is_identical_latin_output("WHY?", "Kenapa?"));
        assert!(!is_identical_latin_output("HUH?", "Hah?"));
        assert!(!is_identical_latin_output("서아", "Seo-ah"));
    }

    #[test]
    fn post_translation_qc_detects_empty_and_residual_source_script() {
        assert!(translation_needs_retry("왜.", ""));
        assert!(translation_needs_retry("왜.", "왜."));
        assert!(translation_needs_retry("자.", "Nah 자."));
        assert!(!translation_needs_retry("왜.", "Kenapa."));
        assert!(translation_needs_retry(
            "HOW ARE YOU DOING TODAY?",
            "HOW ARE YOU DOING TODAY?"
        ));
        assert!(!translation_needs_retry("KIM SEO-AH", "KIM SEO-AH"));
    }
}
