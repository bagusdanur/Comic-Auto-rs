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
        let started = Instant::now();
        let translatable: Vec<(usize, String, String)> = groups
            .iter()
            .enumerate()
            .filter(|(_, g)| {
                !g.is_promo
                    && !g.text.trim().is_empty()
                    && !should_skip_tiny_sfx(&g.text, g.is_sfx)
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
            let prompt = crate::memory::build_translation_prompt_with_vision_and_lang(
                &items,
                glossary,
                memory,
                chapter_context,
                chapter_label,
                vision_hints,
                source_language,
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
                if let Some(raw_tl) = translated_map.get(id) {
                    let cleaned = postprocess_indonesian(raw_tl, memory);
                    if !cleaned.is_empty() {
                        groups[*idx].translation = cleaned;
                    }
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
                let base_retry_prompt = crate::memory::build_translation_prompt_with_vision_and_lang(
                    &retry_payload,
                    glossary,
                    memory,
                    chapter_context,
                    chapter_label,
                    vision_hints,
                    source_language,
                );
                let retry_prompt = format!(
                    "PERBAIKAN QC BAHASA (WAJIB): Bubble berikut gagal diterjemahkan (kosong atau masih mengandung huruf bahasa sumber). \
                     WAJIB terjemahkan SETIAP id ke Bahasa Indonesia alami (termasuk kata singkat 1 suku kata seperti '왜.' => 'Kenapa.', '자.' => 'Nah.'/'Ayo.', '응' => 'Iya.'). \
                     DILARANG keras mengosongkan terjemahan atau menyisakan huruf Korea/Jepang/Mandarin!\n\n{base_retry_prompt}"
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
                        if let Some(raw_tl) = retry_map.get(id) {
                            let cleaned = postprocess_indonesian(raw_tl, memory);
                            if !cleaned.is_empty() && !contains_source_cjk_script(&cleaned) {
                                groups[*idx].translation = cleaned.clone();
                                new_pairs.push((src_text.clone(), cleaned));
                            }
                        }
                    }
                }
            }
            chapter_context.push_pairs(new_pairs);
        }

        let seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        Ok(TranslationResult {
            provider: provider.as_str().to_string(),
            model: used_model,
            seconds,
            groups: groups.to_vec(),
        })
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
                            "temperature": 0.2,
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
                    "temperature": 0.2,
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
    // For tiny <=3 char fragments flagged `is_sfx`, skip unless it is a recognized short dialogue word
    if is_sfx && char_len <= 3 && alnum.is_ascii() {
        let keep_dialogue = matches!(
            lc.as_str(),
            "no" | "yes" | "ok" | "oh" | "ah" | "eh" | "uh" | "um" | "hi" | "hey" | "bye" | "why"
                | "who" | "how" | "now" | "me" | "you" | "he" | "she" | "we" | "us" | "it" | "my"
                | "go" | "run" | "die" | "end" | "mom" | "dad" | "sis" | "bro" | "sir" | "huh"
                | "wow" | "yay" | "ugh" | "ow" | "oof" | "all" | "not" | "too" | "bad" | "mad"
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
