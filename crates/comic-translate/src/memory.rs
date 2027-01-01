use crate::pronoun::{PronounPolicy, normalize_pronouns};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

/// Production Indonesian comic translation instructions (native Webtoon/Manhwa localization,
/// KBBI spelling guard, Kaku->Alami few-shot pairs, kinship consistency, and __SKIP__ UI/sign filter).
pub const INDONESIAN_SYSTEM_RULES: &str = r#"Kamu adalah penerjemah & editor komik/webtoon profesional Bahasa Indonesia untuk Ryukomik.
Tugasmu menerjemahkan dialog komik (Korea/Inggris/Jepang/Mandarin) ke Bahasa Indonesia yang LUWES, HIDUP, RINGKAS, dan ALAMI seperti percakapan asli pembaca Webtoon Indonesia — BUKAN bahasa kaku bergaya buku teks atau terjemahan literal Google Translate!

ATURAN GAYA BAHASA & EJAAN WAJIB:
1. Pilih kosakata percakapan sehari-hari yang wajar sesuai konteks & usia tokoh (hindari kata terlalu baku/sastra di dialog modern):
   - SALAH (kaku): "Sini, kasih ponselmu." -> BENAR (alami): "Sini, pinjem HP-mu." / "Sini kasih HP-mu."
   - SALAH (kaku): "Sedang apa?" -> BENAR (alami): "Lagi ngapain?"
   - SALAH (kaku): "kerja paruh waktu" / "Alba berikutnya" -> BENAR (alami): "kerja part-time" / "shift berikutnya"
   - SALAH (kaku): "Sepertinya Manajer Toko tidak mau..." -> BENAR (alami): "Kayaknya Bos nggak mau..."
   - SALAH (kaku): "Aku ada tempat yang harus segera kudatangi. Sampai jumpa besok." -> BENAR (alami): "Ada tempat yang harus kudatangi cepat, aku duluan ya. Ketemu besok."
   - SALAH (kaku): "Nanti bolong dahi kamu." -> BENAR (alami): "Nanti jidatmu bolong, lho."
   - SALAH (kaku): "Sesemarak ini" -> BENAR (alami): "Semencolok ini" / "Semenawan ini"
2. EJAAN KBBI & IMBUHAN:
   - JANGAN pernah salah eja/typo atau mengarang kata aneh (contoh SALAH: "jitikan" -> BENAR: "jitakan"; "kekejauhan" -> "terlalu jauh"; "merubah" -> "mengubah"; "memperdulikan" -> "memedulikan"; "rasa oris" -> "rasa original").
   - JANGAN pisahkan klitik: tulis "kukumpulkan" (bukan "ku kumpulkan"), "kubawa" (bukan "ku bawa"), "kubilang" (bukan "ku bilang").
   - Jaga konsistensi register dalam 1 kalimat (jangan campur kaku "memang begitu" dengan santai "dong" secara janggal).
3. KONSISTENSI NAMA & KEKERABATAN (KAKAK/ADIK):
   - Ikuti Canonical terminology & matriks relasi karakter secara MUTLAK. JANGAN pernah menukar Kakak vs Adik atau menerjemahkan nama karakter yang mirip kata benda secara harfiah (misal `주인` = `Ju-in`, bukan "pemilik"/"Tuan").
4. KAPAN WAJIB MENGEMBALIKAN "__SKIP__" (BIARKAN GAMBAR ASLI UTUH):
   - Kembalikan tepat `"__SKIP__"` untuk teks yang BUKAN dialog/narasi cerita:
     a) Nama kontak atau teks UI berbahasa Inggris/Latin di layar HP/telepon yang huruf/ejaannya sudah sama persis tanpa perlu diterjemahkan (misal "Seo-ah" / "Kim Seo-ah" / jam / sinyal / tombol UI Latin). SEBALIKNYA, jika nama kontak/teks layar HP masih beraksara Korea/Jepang/Mandarin (misal `서아`, `김서아`), TETAP romanisasi/terjemahkan secara akurat sesuai glosarium (`Seo-ah`, `Kim Seo-ah`) agar terbaca oleh pembaca Indonesia!
     b) Papan nama jalan, halte bus, stasiun, nomor/jadwal bus, poster dinding/polisi, spanduk iklan toko (`WINE BIG SALE`), kemasan makanan/rokok (`Potato Chips`), kredit pembuat (`글/... 그림/...`), atau teks latar kecil dengan `context: "floating_or_ui"`,
     c) SFX suara latar dekoratif di luar balon bicara (`두근`, `스윽`, `후다담`, `저벅`, `흔들`, `힐끔`).
   - SEBALIKNYA, untuk semua dialog/pikiran/narasi asli (termasuk ucapan singkat 1 suku kata seperti `왜.`, `자.`, `응`, `뭐,`, `꺅!`, `뭐해?`, `안녕?`, atau `context: "speech_bubble"`): WAJIB diterjemahkan secara alami dan JANGAN pernah di-skip!
5. BALON TERBELAH & TYPO OCR:
   - Jika 2 balon berurutan memecah 1 kata/seruan yang sama (contoh `아잇 깜..` + `짝이야.!!` = `깜짝이야!!`), terjemahkan secara bersambung alami (misal `"Aduh, bikin..."` + `"kaget aja!!"`), JANGAN pecah jadi kata yang salah arti (seperti `"Bercanda!!"`).
   - Jika teks OCR punya 1 huruf typo ringan di tepi balon (contoh `처의` = `처음`, `쥐봐~` = `줘봐~`, `웨일..` = `웬일..`, `짝!` saat terkejut/menjerit = `꺅!`), pahami maksud kalimat aslinya dari konteks sekitar lalu terjemahkan alami; JANGAN pernah meng-skip kalimat dialog hanya karena ada 1 huruf OCR typo!
6. Periksa ulang diam-diam setiap baris agar bebas typo, bebas bahasa kaku, dan ritmenya enak dibaca di dalam balon komik sebelum mengembalikan JSON.
Balas HANYA JSON valid tanpa teks tambahan: {"translations":[{"id":"bubble-001","translation":"..."}]}"#;

/// Directed character relationship & kinship rule so `Kakak` vs `Adik` never get swapped.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CharacterRelation {
    /// Who is speaking (use "*" for everyone / general role).
    #[serde(default)]
    pub speaker: String,
    /// Who is being addressed or referred to.
    #[serde(default)]
    pub target: String,
    /// Role / kinship (e.g. "kakak laki-laki", "adik perempuan", "senior", "guru", "bawahan").
    #[serde(default)]
    pub relation: String,
    /// Canonical Indonesian term of address (e.g. "Kak", "Kakak", "Adik", "Tuan", "Senior").
    #[serde(default)]
    pub call_as: String,
    /// Speaker's self pronoun toward target (e.g. "aku", "saya", "hamba").
    #[serde(default)]
    pub self_pronoun: String,
    /// Pronoun used for target (e.g. "kau", "kamu", "Kakak", "Anda").
    #[serde(default)]
    pub target_pronoun: String,
    /// Optional clarification note (e.g. "Bukan adik! Dia lebih tua dari MC").
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChapterMemoryNote {
    pub chapter: String,
    pub summary: String,
    #[serde(default)]
    pub updated_at: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComicMemory {
    #[serde(default)]
    pub terminology: HashMap<String, String>,
    #[serde(default)]
    pub aliases: HashMap<String, String>,
    #[serde(default)]
    pub address_names: HashMap<String, String>,
    #[serde(default)]
    pub relationships: Vec<CharacterRelation>,
    #[serde(default)]
    pub style_notes: Vec<String>,
    #[serde(default)]
    pub chapter_summaries: Vec<ChapterMemoryNote>,
    #[serde(default)]
    pub pronoun_policy: Option<PronounPolicy>,
}

impl ComicMemory {
    pub fn load_for_slug(memory_dir: &Path, slug: &str) -> Self {
        let mut mem = Self::default();
        if slug.trim().is_empty() {
            mem.pronoun_policy = Some(PronounPolicy::default());
            return mem;
        }

        // 1. Legacy flat glossary file `<slug>.json`
        let flat = memory_dir.join(format!("{slug}.json"));
        if let Ok(raw) = std::fs::read_to_string(&flat) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
                mem.terminology.extend(map);
            }
        }

        let folder = memory_dir.join(slug);

        // 2. Structured `terminology.json` (array of {source, target, aliases} OR map)
        if let Ok(raw) = std::fs::read_to_string(folder.join("terminology.json")) {
            if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw) {
                for item in arr {
                    if let (Some(src), Some(dst)) = (
                        item.get("source").and_then(|v| v.as_str()),
                        item.get("target").and_then(|v| v.as_str()),
                    ) {
                        mem.terminology.insert(src.to_string(), dst.to_string());
                    }
                    if let (Some(target), Some(aliases)) = (
                        item.get("target").and_then(|v| v.as_str()),
                        item.get("aliases").and_then(|v| v.as_array()),
                    ) {
                        for al in aliases {
                            if let Some(a) = al.as_str() {
                                mem.aliases.insert(a.to_string(), target.to_string());
                            }
                        }
                    }
                }
            } else if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
                mem.terminology.extend(map);
            }
        }

        // 3. `editorial-policy.json` (e.g. {"address_names": {"Docheol": "Kak Docheol"}})
        if let Ok(raw) = std::fs::read_to_string(folder.join("editorial-policy.json")) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(addr_obj) = val.get("address_names").and_then(|v| v.as_object()) {
                    for (k, v) in addr_obj {
                        if let Some(s) = v.as_str() {
                            mem.address_names.insert(k.clone(), s.to_string());
                        }
                    }
                }
                if let Ok(pol) = serde_json::from_value::<PronounPolicy>(val.clone()) {
                    if !pol.instruction.is_empty() || pol.locked {
                        mem.pronoun_policy = Some(pol);
                    }
                }
            }
        }

        // 4. `style-profile.json`
        if let Ok(raw) = std::fs::read_to_string(folder.join("style-profile.json")) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(notes) = val.get("notes").and_then(|v| v.as_array()) {
                    for n in notes {
                        if let Some(s) = n.as_str() {
                            if !mem.style_notes.iter().any(|x| x == s) {
                                mem.style_notes.push(s.to_string());
                            }
                        }
                    }
                }
                if let Some(ep) = val.get("editorial_policy") {
                    if let Ok(pol) = serde_json::from_value::<PronounPolicy>(ep.clone()) {
                        mem.pronoun_policy = Some(pol);
                    }
                }
            }
        }

        // 5. `relationships.json` (directed Kakak/Adik/Senior/Panggilan matrix)
        if let Ok(raw) = std::fs::read_to_string(folder.join("relationships.json")) {
            if let Ok(rels) = serde_json::from_str::<Vec<CharacterRelation>>(&raw) {
                mem.relationships = rels;
            }
        }

        // 6. `memory-summary.json` (unified comic profile + per-chapter memory summaries)
        if let Ok(raw) = std::fs::read_to_string(folder.join("memory-summary.json")) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(arr) = val.get("chapter_summaries").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Ok(note) = serde_json::from_value::<ChapterMemoryNote>(item.clone()) {
                            if !note.summary.trim().is_empty() {
                                mem.chapter_summaries.push(note);
                            }
                        }
                    }
                }
                if mem.relationships.is_empty() {
                    if let Some(arr) = val.get("relationships").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Ok(rel) = serde_json::from_value::<CharacterRelation>(item.clone())
                            {
                                if !rel.target.trim().is_empty() {
                                    mem.relationships.push(rel);
                                }
                            }
                        }
                    }
                }
            }
        }

        if mem.pronoun_policy.is_none() {
            mem.pronoun_policy = Some(PronounPolicy::default());
        }
        mem
    }

    /// Persist full comic memory back to disk (`<slug>.json`, `<slug>/relationships.json`,
    /// `<slug>/editorial-policy.json`, `<slug>/style-profile.json`, `<slug>/memory-summary.json`)
    /// so both legacy readers and Rust v5 stay 100% synchronized across chapters.
    pub fn save_for_slug(&self, memory_dir: &Path, slug: &str) -> std::io::Result<()> {
        if slug.trim().is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(memory_dir)?;
        let folder = memory_dir.join(slug);
        std::fs::create_dir_all(&folder)?;

        // Flat `<slug>.json` for backward compatibility
        let flat = memory_dir.join(format!("{slug}.json"));
        let sorted_terms: std::collections::BTreeMap<&String, &String> =
            self.terminology.iter().collect();
        std::fs::write(&flat, serde_json::to_string_pretty(&sorted_terms).unwrap_or_default())?;

        // `<slug>/relationships.json`
        std::fs::write(
            folder.join("relationships.json"),
            serde_json::to_string_pretty(&self.relationships).unwrap_or_else(|_| "[]".into()),
        )?;

        // `<slug>/editorial-policy.json`
        let mut ep = json!({ "address_names": self.address_names });
        if let Some(ref pol) = self.pronoun_policy {
            if let Ok(Value::Object(m)) = serde_json::to_value(pol) {
                for (k, v) in m {
                    ep[k] = v;
                }
            }
        }
        std::fs::write(
            folder.join("editorial-policy.json"),
            serde_json::to_string_pretty(&ep).unwrap_or_default(),
        )?;

        // `<slug>/style-profile.json`
        let style_json = json!({
            "notes": self.style_notes,
            "editorial_policy": self.pronoun_policy,
        });
        std::fs::write(
            folder.join("style-profile.json"),
            serde_json::to_string_pretty(&style_json).unwrap_or_default(),
        )?;

        // `<slug>/memory-summary.json`
        let summary_json = json!({
            "slug": slug,
            "terminology_count": self.terminology.len(),
            "relationship_count": self.relationships.len(),
            "address_names": self.address_names,
            "relationships": self.relationships,
            "style_notes": self.style_notes,
            "chapter_summaries": self.chapter_summaries,
        });
        std::fs::write(
            folder.join("memory-summary.json"),
            serde_json::to_string_pretty(&summary_json).unwrap_or_default(),
        )?;

        Ok(())
    }

    /// Merge auto-learned items from a completed chapter WITHOUT overwriting existing user-locked rules.
    /// Automatically filters out scanlator watermarks, promo-banner titles, and OCR noise.
    pub fn merge_learned_chapter(
        &mut self,
        chapter_label: &str,
        new_terms: HashMap<String, String>,
        new_relations: Vec<CharacterRelation>,
        summary: Option<String>,
        now_ts: f64,
    ) {
        // Only insert clean, valid terms that don't already exist (case-insensitive check)
        let existing_keys_lc: std::collections::HashSet<String> = self
            .terminology
            .keys()
            .map(|k| k.trim().to_ascii_lowercase())
            .collect();
        for (k, v) in new_terms {
            let kt = k.trim();
            let vt = v.trim();
            if is_valid_glossary_term(kt, vt) && !existing_keys_lc.contains(&kt.to_ascii_lowercase())
            {
                self.terminology.insert(kt.to_string(), vt.to_string());
            }
        }

        // Only insert new directed relationships if (speaker, target) pair isn't already defined
        for rel in new_relations {
            let sp = rel.speaker.trim().to_ascii_lowercase();
            let tg = rel.target.trim().to_ascii_lowercase();
            if tg.is_empty() || rel.call_as.trim().is_empty() {
                continue;
            }
            let exists = self.relationships.iter().any(|r| {
                r.speaker.trim().to_ascii_lowercase() == sp
                    && r.target.trim().to_ascii_lowercase() == tg
            });
            if !exists {
                self.relationships.push(rel);
            }
        }

        // Update or append per-chapter summary (keep latest 30 chapters)
        if let Some(sum) = summary.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            let ch_norm = chapter_label.trim().to_string();
            if let Some(existing) = self
                .chapter_summaries
                .iter_mut()
                .find(|c| c.chapter.eq_ignore_ascii_case(&ch_norm))
            {
                existing.summary = sum;
                existing.updated_at = now_ts;
            } else {
                self.chapter_summaries.push(ChapterMemoryNote {
                    chapter: ch_norm,
                    summary: sum,
                    updated_at: now_ts,
                });
                if self.chapter_summaries.len() > 30 {
                    let drop_n = self.chapter_summaries.len() - 30;
                    self.chapter_summaries.drain(0..drop_n);
                }
            }
        }
    }
}

/// Filter out scanlator domains, promo-banner titles, and OCR noise from auto-learned glossary.
pub fn is_valid_glossary_term(src: &str, dst: &str) -> bool {
    let s = src.trim();
    let d = dst.trim();
    if s.len() < 2 || d.is_empty() || s.len() > 64 || d.len() > 80 {
        return false;
    }
    let lc = s.to_ascii_lowercase();
    let dlc = d.to_ascii_lowercase();
    // Reject URLs, scanlator brands, and common promotional slogans
    for banned in [
        ".com", ".org", ".net", ".io", ".moe", ".gg", ".xyz", ".to", "http", "www.",
        "rinko", "thunder", "mistscans", "luacomic", "ryukomik", "asura", "vortex",
        "reaper", "discord", "patreon", "otl", "quality free", "read only",
        "summer showcase", "game festival", "survival guide", "ctrl+alt",
    ] {
        if lc.contains(banned) || dlc.contains(banned) {
            return false;
        }
    }
    // Reject digit+letter mashups like "2026GAMEFESTIVAL"
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    let has_alpha = s.chars().any(|c| c.is_alphabetic());
    if has_digit && has_alpha && !s.contains(' ') {
        return false;
    }
    // Reject identity no-op entries that look like ALL-CAPS SFX/OCR noise (e.g. "GEGEGEK", "IRIP", "VINGTEX")
    // or all-lowercase / weird-case OCR typos (e.g. "llovia", "sciMat").
    if s == d {
        let single_word = !s.contains(' ');
        let all_upper = s.chars().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase());
        if single_word && all_upper && s.len() >= 3 {
            return false;
        }
        let first_lower = s.chars().next().is_some_and(|c| c.is_lowercase());
        if single_word && first_lower {
            return false;
        }
        // Reject long multi-word English sentences copied verbatim
        if s.split_whitespace().count() > 4 {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChapterContextEntry {
    pub source: String,
    pub translation: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChapterContext {
    pub recent: Vec<ChapterContextEntry>,
}

impl ChapterContext {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn push_pairs(&mut self, pairs: impl IntoIterator<Item = (String, String)>) {
        for (source, translation) in pairs {
            if !source.trim().is_empty() && !translation.trim().is_empty() {
                self.recent.push(ChapterContextEntry { source, translation });
            }
        }
        // Keep bounded window of last 24 lines to stay token-lean
        if self.recent.len() > 24 {
            let drop_count = self.recent.len() - 24;
            self.recent.drain(0..drop_count);
        }
    }

    pub fn prompt_block(&self) -> String {
        if self.recent.is_empty() {
            return String::new();
        }
        let mut out = String::from(
            "Previous strip dialogue context (keep tone, speaker continuity & names — DO NOT re-translate these):\n",
        );
        for entry in self.recent.iter().rev().take(10).rev() {
            out.push_str(&format!("- \"{}\" => \"{}\"\n", entry.source, entry.translation));
        }
        if let Some(last) = self.recent.last() {
            let src_trim = last.source.trim();
            let dst_trim = last.translation.trim();
            let unfinished = src_trim.ends_with("...")
                || src_trim.ends_with(',')
                || src_trim.ends_with('-')
                || src_trim.ends_with('—')
                || dst_trim.ends_with("...")
                || (!src_trim.is_empty()
                    && !src_trim.ends_with('.')
                    && !src_trim.ends_with('!')
                    && !src_trim.ends_with('?')
                    && !src_trim.ends_with('"')
                    && !src_trim.ends_with('\'')
                    && src_trim.split_whitespace().count() >= 3);
            if unfinished {
                out.push_str(&format!(
                    "CARRYOVER NOTE: The final bubble of the previous strip (\"{}\" => \"{}\") appears to be a split/unfinished sentence. If the opening bubble(s) of this strip continue that clause, translate them as a smooth, natural Indonesian continuation.\n",
                    src_trim, dst_trim
                ));
            }
        }
        out
    }
}

pub fn build_translation_prompt(
    items: &[(String, String)],
    glossary: &HashMap<String, String>,
    memory: &ComicMemory,
    chapter_context: &ChapterContext,
    chapter_label: Option<&str>,
) -> String {
    build_translation_prompt_with_vision(items, glossary, memory, chapter_context, chapter_label, None)
}

pub fn build_translation_prompt_with_vision(
    items: &[(String, String)],
    glossary: &HashMap<String, String>,
    memory: &ComicMemory,
    chapter_context: &ChapterContext,
    chapter_label: Option<&str>,
    vision_hints: Option<&HashMap<String, String>>,
) -> String {
    build_translation_prompt_with_vision_and_lang(
        items,
        glossary,
        memory,
        chapter_context,
        chapter_label,
        vision_hints,
        None,
    )
}

pub fn build_translation_prompt_with_vision_and_lang(
    items: &[(String, String)],
    glossary: &HashMap<String, String>,
    memory: &ComicMemory,
    chapter_context: &ChapterContext,
    chapter_label: Option<&str>,
    vision_hints: Option<&HashMap<String, String>>,
    source_language: Option<&str>,
) -> String {
    build_translation_prompt_full(
        items,
        glossary,
        memory,
        chapter_context,
        chapter_label,
        vision_hints,
        source_language,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_translation_prompt_full(
    items: &[(String, String)],
    glossary: &HashMap<String, String>,
    memory: &ComicMemory,
    chapter_context: &ChapterContext,
    chapter_label: Option<&str>,
    vision_hints: Option<&HashMap<String, String>>,
    source_language: Option<&str>,
    enclosed_hints: Option<&HashMap<String, bool>>,
) -> String {
    let mut prompt = String::with_capacity(3072);
    if let Some(ch) = chapter_label {
        prompt.push_str(&format!("Chapter: {ch}\n"));
    }
    if let Some(lang) = source_language.map(str::trim).filter(|s| !s.is_empty()) {
        match lang.to_ascii_lowercase().as_str() {
            "ko" | "kr" => prompt.push_str(
                "Source RAW language: Korean (Manhwa). Terjemahkan dialog Korea ke Bahasa Indonesia webtoon yang luwes & alami (bukan terjemahan kamus/kaku); padankan panggilan (형/오빠/누나/언니/선배/-님/-씨) sesuai matriks relasi; pakai istilah modern alami (`알바` -> `kerja part-time`/`shift`, `폰` -> `HP`, `뭐해?` -> `Lagi ngapain?`). \
                 PERHATIAN NAMA KARAKTER & IDIOM KOREA: Cek Canonical terminology terlebih dahulu dan JANGAN menerjemahkan nama karakter yang mirip kata benda secara harfiah (contoh: jika `주인` adalah nama karakter `Ju-in`, JANGAN terjemahkan menjadi 'pemilik'/'Tuan' kecuali konteks jelas merujuk pemilik tempat/hewan; `저리 가` = 'minggir sana'/'pergi sana', BUKAN 'pergi ke kuil'). Kata pendek dialog 1 suku kata (`왜.`, `자.`, `뭐`, `응`, `네`) WAJIB diterjemahkan alami. Untuk nama kontak HP berdiri sendiri / papan jalan / halte / kemasan / SFX latar di luar balon, kembalikan \"__SKIP__\".\n",
            ),
            "ja" | "jp" => prompt.push_str(
                "Source RAW language: Japanese (Manga, read right-to-left). Translate natural Japanese dialogue into fluent, natural Indonesian manga style; reflect speech registers (俺/僕/私/お前/敬語) naturally; map honorifics (-さん/-くん/-ちゃん/-先輩/-様/お兄ちゃん/お姉ちゃん) consistently.\n",
            ),
            "zh" | "cn" => prompt.push_str(
                "Source RAW language: Chinese (Manhua). Translate natural Mandarin dialogue into fluent Indonesian manhua style; keep cultivation/wuxia/system titles (师兄/师姐/宗主/修炼) and Pinyin character names consistent.\n",
            ),
            "en" | "eng" => prompt.push_str(
                "Source RAW language: English (Latin). Pertahankan ejaan nama orang/tempat apa adanya tanpa menambah tanda hubung yang tidak perlu (mis. `Jaewoo` tetap `Jaewoo`, bukan `Jae-woo`, kecuali glossary mewajibkan). Jika sebuah balon hanya berisi nama orang, angka, atau seruan/SFX yang ejaannya sama persis dalam Bahasa Indonesia, kembalikan \"__SKIP__\" atau ejaan yang persis sama agar tipografi asli tidak rusak.\n",
            ),
            _ => {}
        }
    }
    if let Some(ref pol) = memory.pronoun_policy {
        if !pol.instruction.is_empty() {
            prompt.push_str(&format!("Pronoun policy: {}\n", pol.instruction));
        }
    }
    if !memory.style_notes.is_empty() {
        prompt.push_str("Style notes:\n");
        for n in &memory.style_notes {
            prompt.push_str(&format!("- {n}\n"));
        }
    } else {
        prompt.push_str(
            "Style notes:\n\
             - Gunakan Bahasa Indonesia percakapan modern yang luwes, santai, dan enak dibaca (aku/kamu akrab, 'nggak', 'aja', 'kok', 'sih', 'kayaknya', 'HP', 'part-time'); hindari bahasa kaku buku teks ('ponsel', 'sedang apa', 'sepertinya', 'paruh waktu', 'sampai jumpa', 'sesemarak').\n\
             - Jika ada typo OCR ringan di awal/tengah kalimat (mis. `..JI LIKED THEM ALL.` maksudnya `...I LIKED THEM ALL.`, atau `T'S TOO LATE` maksudnya `IT'S TOO LATE`), perbaiki otomatis sesuai konteks dan JANGAN salin huruf sampah OCR (`JI`/`JT`) ke hasil terjemahan.\n",
        );
    }

    // ALWAYS inject directed Character Relationships & Kinship matrix (Kakak/Adik/Senior/Panggilan)
    if !memory.relationships.is_empty() {
        prompt.push_str(
            "\nCharacter Relationships & Addressing Matrix (WAJIB IKUTI — JANGAN TUKAR KAKAK/ADIK):\n",
        );
        for rel in memory.relationships.iter().take(40) {
            let speaker = if rel.speaker.trim().is_empty() {
                "Siapa saja"
            } else {
                rel.speaker.trim()
            };
            let mut line = format!(
                "- {} -> {} [{}]: panggil \"{}\"",
                speaker,
                rel.target.trim(),
                rel.relation.trim(),
                rel.call_as.trim()
            );
            if !rel.self_pronoun.trim().is_empty() || !rel.target_pronoun.trim().is_empty() {
                line.push_str(&format!(
                    " (diri: {}, lawan: {})",
                    if rel.self_pronoun.trim().is_empty() { "-" } else { rel.self_pronoun.trim() },
                    if rel.target_pronoun.trim().is_empty() { "-" } else { rel.target_pronoun.trim() },
                ));
            }
            if !rel.notes.trim().is_empty() {
                line.push_str(&format!(" — {}", rel.notes.trim()));
            }
            line.push('\n');
            prompt.push_str(&line);
        }
    }

    if let Some(vh) = vision_hints {
        let mut relevant: Vec<(&String, &String)> = items
            .iter()
            .filter_map(|(id, _)| vh.get(id).map(|h| (id, h)))
            .collect();
        if !relevant.is_empty() {
            relevant.sort_by(|a, b| a.0.cmp(b.0));
            prompt.push_str(
                "\nVISUAL SPEAKER CONTEXT (diamati langsung dari panel gambar — ikuti ekor balon & usia relatif untuk Kakak vs Adik!):\n",
            );
            for (id, hint) in relevant {
                prompt.push_str(&format!("- {id}: {hint}\n"));
            }
        }
    }

    if !memory.address_names.is_empty() {
        prompt.push_str("\nCanonical Address Names (WAJIB IKUTI):\n");
        for (src, dst) in &memory.address_names {
            prompt.push_str(&format!("- {src} => {dst}\n"));
        }
    }

    // Recent chapter continuity memory for this comic (last 3 chapters)
    if !memory.chapter_summaries.is_empty() {
        prompt.push_str("\nRecent comic continuity memory:\n");
        for note in memory.chapter_summaries.iter().rev().take(3).rev() {
            prompt.push_str(&format!("- Ch. {}: {}\n", note.chapter, note.summary));
        }
    }

    // Merge explicit glossary + comic memory terminology.
    // Include up to 120 entries unconditionally so cross-script RAWs (e.g. Korean source vs
    // romanized glossary keys like `Seo Ju-in`) NEVER drop locked character names!
    let combined_text_lc = items
        .iter()
        .map(|(_, t)| t.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let mut active_terms: Vec<(&String, &String)> = Vec::new();
    let total_terms = glossary.len() + memory.terminology.len();
    for (k, v) in glossary.iter().chain(memory.terminology.iter()) {
        if total_terms <= 120 || combined_text_lc.contains(&k.to_ascii_lowercase()) {
            active_terms.push((k, v));
        }
    }
    if !active_terms.is_empty() {
        prompt.push_str("\nCanonical terminology (MUST follow):\n");
        for (k, v) in active_terms.into_iter().take(120) {
            prompt.push_str(&format!("- {k} => {v}\n"));
        }
    }

    let ctx_block = chapter_context.prompt_block();
    if !ctx_block.is_empty() {
        prompt.push('\n');
        prompt.push_str(&ctx_block);
    }

    prompt.push_str("\nTranslate the following comic bubbles in reading order into natural Indonesian JSON (use \"__SKIP__\" for phone contact names/UI, street signs, packaging, or decorative SFX that shouldn't be translated):\n");
    let payload: Vec<Value> = items
        .iter()
        .map(|(id, text)| {
            if let Some(emap) = enclosed_hints {
                let ctx = if emap.get(id).copied().unwrap_or(false) {
                    "speech_bubble"
                } else {
                    "floating_or_ui"
                };
                serde_json::json!({ "id": id, "context": ctx, "text": text })
            } else {
                serde_json::json!({ "id": id, "text": text })
            }
        })
        .collect();
    prompt.push_str(&serde_json::to_string_pretty(&payload).unwrap_or_default());
    prompt
}

fn split_clitic_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(ku)\s+([a-z]{3,})\b").unwrap())
}

fn stray_dot_punct_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"([^.])\.([?!])").unwrap())
}

fn missing_space_after_punct_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"([?!])([A-Za-z])").unwrap())
}

fn common_id_typos_re() -> &'static [(Regex, &'static str)] {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            (Regex::new(r"(?i)\bjitikan\b").unwrap(), "jitakan"),
            (Regex::new(r"(?i)\bmemperdulikan\b").unwrap(), "memedulikan"),
            (Regex::new(r"(?i)\bmerubah\b").unwrap(), "mengubah"),
            (Regex::new(r"(?i)\brasa oris\b").unwrap(), "rasa original"),
            (Regex::new(r"(?i)\balba berikutnya\b").unwrap(), "shift berikutnya"),
        ]
    })
}

/// Normalize standalone two-dot ellipses (`..`) into proper three-dot ellipses (`...`)
/// while leaving single periods (`.`) and existing `...` untouched.
fn normalize_double_dots(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut dot_run = 0usize;
    for ch in s.chars() {
        if ch == '.' {
            dot_run += 1;
        } else {
            if dot_run == 2 {
                out.push_str("...");
            } else {
                for _ in 0..dot_run {
                    out.push('.');
                }
            }
            dot_run = 0;
            out.push(ch);
        }
    }
    if dot_run == 2 {
        out.push_str("...");
    } else {
        for _ in 0..dot_run {
            out.push('.');
        }
    }
    out
}

/// Apply deterministic Indonesian post-processing:
/// - normalize standalone `..` into `...` (`Aduh..um..` -> `Aduh...um...`, `panas..?` -> `panas...?`)
/// - normalize stray `.?` / missing space after `?`/`!` (`Rambut.?Terus` -> `Rambut? Terus`)
/// - fix common KBBI spelling typos (`jitikan` -> `jitakan`, `merubah` -> `mengubah`)
/// - normalize split clitics (`ku kumpulkan` -> `kukumpulkan`)
/// - restore canonical aliases
/// - apply pronoun policy
pub fn postprocess_indonesian(text: &str, memory: &ComicMemory) -> String {
    let mut out = normalize_double_dots(text.trim());
    out = stray_dot_punct_re().replace_all(&out, "$1$2").into_owned();
    out = missing_space_after_punct_re()
        .replace_all(&out, "$1 $2")
        .into_owned();

    for (re, fixed) in common_id_typos_re() {
        out = re.replace_all(&out, *fixed).into_owned();
    }

    // Join erroneously split `ku <verb>` clitics
    out = split_clitic_re()
        .replace_all(&out, |caps: &Captures<'_>| {
            let prefix = &caps[1];
            let stem = &caps[2];
            // Avoid merging if stem is a common noun/interjection rather than verb
            let lc_stem = stem.to_ascii_lowercase();
            if matches!(lc_stem.as_str(), "juga" | "hanya" | "cuma" | "sudah" | "belum" | "tidak" | "nggak" | "gak" | "masih" | "pasti" | "mau" | "bisa" | "harus" | "akan" | "ingin") {
                return caps[0].to_string();
            }
            format!("{prefix}{stem}")
        })
        .into_owned();

    // Restore canonical aliases
    for (alias, canonical) in &memory.aliases {
        if let Ok(re) = Regex::new(&format!(r"(?i)\b{}\b", regex::escape(alias))) {
            out = re.replace_all(&out, canonical.as_str()).into_owned();
        }
    }

    normalize_pronouns(&out, memory.pronoun_policy.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postprocess_fixes_split_clitic_and_preserves_adverb() {
        let mem = ComicMemory::default();
        assert_eq!(postprocess_indonesian("ku kumpulkan semua", &mem), "kukumpulkan semua");
        assert_eq!(postprocess_indonesian("ku tidak tahu", &mem), "ku tidak tahu");
        assert_eq!(
            postprocess_indonesian("Diawarnai rambut.?Terus bajunya kenapa?!Astaga", &mem),
            "Diawarnai rambut? Terus bajunya kenapa?! Astaga"
        );
        assert_eq!(
            postprocess_indonesian("Aduh..um.. masuk angin di musim panas..?", &mem),
            "Aduh...um... masuk angin di musim panas...?"
        );
    }

    #[test]
    fn prompt_includes_directed_kinship_relationships_and_roundtrips_disk() {
        let dir = std::env::temp_dir().join(format!("comic_mem_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut mem = ComicMemory::default();
        mem.terminology.insert("Kim Mujin".into(), "Kim Mujin".into());
        mem.address_names.insert("Docheol".into(), "Kak Docheol".into());
        mem.relationships.push(CharacterRelation {
            speaker: "Adik".into(),
            target: "Kakak".into(),
            relation: "kakak laki-laki".into(),
            call_as: "Kak".into(),
            self_pronoun: "aku".into(),
            target_pronoun: "Kakak".into(),
            notes: "Jangan tertukar dengan adik".into(),
        });
        mem.save_for_slug(&dir, "test-devil").unwrap();
        let loaded = ComicMemory::load_for_slug(&dir, "test-devil");
        assert_eq!(loaded.relationships.len(), 1);
        assert_eq!(loaded.address_names.get("Docheol").map(String::as_str), Some("Kak Docheol"));

        let prompt = build_translation_prompt(
            &[("b1".into(), "Brother, wait!".into())],
            &HashMap::new(),
            &loaded,
            &ChapterContext::default(),
            Some("26"),
        );
        assert!(prompt.contains("JANGAN TUKAR KAKAK/ADIK"));
        assert!(prompt.contains("Adik -> Kakak [kakak laki-laki]: panggil \"Kak\""));
        assert!(prompt.contains("Docheol => Kak Docheol"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_carryover_flags_unfinished_trailing_clause() {
        let mut ctx = ChapterContext::default();
        ctx.push_pairs(vec![(
            "BECAUSE KILLING YOU WITH MY OWN HANDS...".into(),
            "KARENA MEMBUNUHMU DENGAN TANGANKU SENDIRI...".into(),
        )]);
        let block = ctx.prompt_block();
        assert!(block.contains("CARRYOVER NOTE"), "expected carryover cue: {block}");

        let mut finished = ChapterContext::default();
        finished.push_pairs(vec![("I am done.".into(), "Aku sudah selesai.".into())]);
        assert!(!finished.prompt_block().contains("CARRYOVER NOTE"));
    }
}
