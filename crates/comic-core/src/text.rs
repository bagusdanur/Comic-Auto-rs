/// Shared text-comparison helpers used by both translation (`comic-translate`) and
/// cleaning (`comic-clean`) so identical/unchanged Latin text (names, exclamations,
/// numbers, SFX) is consistently preserved pixel-for-pixel without erasure or redraw.

/// Returns `true` when `text` contains Korean Hangul, Japanese Kana, or CJK Hanzi.
/// Cross-script RAWs MUST be translated/romanized rather than skipped as identical Latin.
pub fn contains_cjk_script(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0xAC00..=0xD7AF // Hangul Syllables
                | 0x1100..=0x11FF // Hangul Jamo
                | 0x3130..=0x318F // Hangul Compatibility Jamo
                | 0x3040..=0x30FF // Hiragana & Katakana
                | 0x4E00..=0x9FFF // CJK Unified Ideographs
                | 0x3400..=0x4DBF // CJK Extension A
        )
    })
}

/// Normalize text by keeping only lowercase alphanumeric characters
/// (strips spaces, hyphens, dashes, quotes, punctuation, ellipses).
pub fn normalize_alnum_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Classic visually confusable OCR glyph pairs (especially on jagged/spiky display fonts),
/// strictly excluding English->Indonesian orthographic loanword adaptations (`c<->k`, `c<->s`,
/// `y<->i`, `v<->f`, `z<->s`, `x<->s`, `e<->i`, `u<->o`, `f<->p`).
fn is_ocr_confusable_pair(a: char, b: char) -> bool {
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    matches!(
        (x, y),
        ('j', 't') // jagged stylized 'J' misread as 'T' (e.g. "TAEWOO!" -> "Jae-woo!")
            | ('i', 'l')
            | ('1', 'i')
            | ('1', 'l')
            | ('i', 'j')
            | ('j', 'l')
            | ('0', 'o')
            | ('o', 'q')
            | ('d', 'o')
            | ('8', 'b')
            | ('5', 's')
            | ('2', 'z')
            | ('6', 'g')
            | ('9', 'g')
            | ('e', 'f')
            | ('c', 'g')
            | ('c', 'o')
            | ('m', 'n')
            | ('h', 'n')
            | ('b', 'h')
            | ('n', 'r')
            | ('u', 'v')
            | ('m', 'w')
            | ('a', 'r')
            | ('p', 'r')
            | ('k', 'r')
            | ('k', 'x')
            | ('b', 'd')
    )
}

/// English->Indonesian cognate spelling changes that represent genuine translation, NOT OCR typos.
fn is_en_id_loanword_pair(a: char, b: char) -> bool {
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    matches!(
        (x, y),
        ('c', 'k')
            | ('c', 's')
            | ('i', 'y')
            | ('f', 'v')
            | ('s', 'z')
            | ('s', 'x')
            | ('e', 'i')
            | ('o', 'u')
            | ('f', 'p')
    )
}

fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Returns `true` when source text is already Latin/ASCII (not Korean/Japanese/Chinese) and the
/// translated Indonesian output is effectively identical:
/// 1. Exact alphanumeric match after ignoring case, spaces, hyphens, and punctuation
///    (e.g. `"JAEWOO!"` -> `"JAE-WOO!"`, `"GU YEWON"` -> `"Gu Yewon"`, `"OK!"` -> `"Ok."`, `"100%"` -> `"100%"`).
/// 2. Pure-punctuation unchanged bubbles (e.g. `"..."` -> `"..."`, `"?!"` -> `"?!"`).
/// 3. OCR 1-char visual-confusion typo on unchanged Latin proper names / display shouts
///    (e.g. stylized `"JAEWOO!"` misread by OCR as `"TAEWOO!"` -> LLM `"Jae-woo!"`, or
///    `"GU YEW0N"` -> `"Gu Yewon"`, or repeated-vowel OCR drop `"JAEWO..! HAN JAEWOO..!!"` ->
///    `"Jae-woo...! Han Jae-woo...!!"`), while still translating real English->Indonesian
///    short words & loanwords (`"HUH?" -> "Hah?"`, `"SEX." -> "Seks."`, `"MUSIC?" -> "Musik?"`,
///    `"SYSTEM" -> "Sistem"`, `"JACKET" -> "Jaket"`, `"MOMENT" -> "Momen"`).
pub fn is_identical_latin_text(src: &str, tl: &str) -> bool {
    if contains_cjk_script(src) {
        return false;
    }
    let ns = normalize_alnum_lower(src);
    let nt = normalize_alnum_lower(tl);

    // Pure punctuation/symbols (no letters/digits in either source or translation)
    if ns.is_empty() && nt.is_empty() {
        return !src.trim().is_empty();
    }
    if ns.is_empty() || nt.is_empty() {
        return false;
    }
    if ns == nt {
        return true;
    }

    // OCR-typo-tolerant match for unchanged Latin names, shouts, and short labels
    let src_words = src.split_whitespace().count();
    let tl_words = tl.split_whitespace().count();
    if src_words > 4 || tl_words > 4 {
        return false;
    }

    let a: Vec<char> = ns.chars().collect();
    let b: Vec<char> = nt.chars().collect();
    let min_len = a.len().min(b.len());
    let max_len = a.len().max(b.len());
    if min_len < 5 {
        return false;
    }

    let dist = levenshtein_chars(&a, &b);
    if dist == 1 {
        if a.len() == b.len() {
            // Single character substitution: accept ONLY visually confusable OCR glyph pairs
            if let Some((&ca, &cb)) = a.iter().zip(b.iter()).find(|(x, y)| x != y) {
                return is_ocr_confusable_pair(ca, cb) && !is_en_id_loanword_pair(ca, cb);
            }
            return false;
        }
        // Single character insertion/deletion (`|len(a) - len(b)| == 1`)
        let (shorter, longer) = if a.len() < b.len() { (&a, &b) } else { (&b, &a) };
        let mut diff_idx = shorter.len();
        for i in 0..shorter.len() {
            if shorter[i] != longer[i] {
                diff_idx = i;
                break;
            }
        }
        let extra = longer[diff_idx];
        let is_repeated_vowel = matches!(extra, 'a' | 'e' | 'i' | 'o' | 'u')
            && ((diff_idx > 0 && longer[diff_idx - 1] == extra)
                || (diff_idx + 1 < longer.len() && longer[diff_idx + 1] == extra));
        // 1. Repeated-vowel OCR drop/stutter (e.g. "JAEWO" vs "JAEWOO", "AAAAH" vs "AAAH")
        if is_repeated_vowel {
            return true;
        }
        // 2. Leading clipped edge character on stylized font (e.g. "AEWOO!" vs "Jae-woo!")
        if diff_idx == 0 && max_len >= 6 {
            return true;
        }
        // 3. Long multi-token proper name with 1 missing/extra char (e.g. "JAEWO..! HAN JAEWOO..!!")
        if min_len >= 10 {
            return true;
        }
        return false;
    }

    // Multi-word / long proper name with up to 2 minor OCR artifacts (>= 83% identical)
    if dist == 2 && min_len >= 12 {
        // Guard against English->Indonesian cognate pairs if lengths match
        if a.len() == b.len() {
            let mut all_ocr_like = true;
            for (&ca, &cb) in a.iter().zip(b.iter()) {
                if ca != cb && is_en_id_loanword_pair(ca, cb) {
                    all_ocr_like = false;
                    break;
                }
            }
            return all_ocr_like;
        }
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_identical_and_ocr_misread_latin_names_and_preserves_real_translations() {
        // Exact normalized matches (case, punctuation, hyphens, spaces ignored)
        assert!(is_identical_latin_text("JAEWOO!", "JAE-WOO!"));
        assert!(is_identical_latin_text("JAEWOO!", "Jae-woo!"));
        assert!(is_identical_latin_text("GU YEWON", "Gu Yewon"));
        assert!(is_identical_latin_text("\"GU YEWON\"", "Gu Yewon"));
        assert!(is_identical_latin_text("Kim Seo-ah", "Kim Seo-ah"));
        assert!(is_identical_latin_text("SEO-AH", "Seo-ah"));
        assert!(is_identical_latin_text("OK!", "Ok."));
        assert!(is_identical_latin_text("HAHAHA", "Ha-ha-ha"));
        assert!(is_identical_latin_text("100%", "100%"));
        assert!(is_identical_latin_text("...", "..."));

        // Stylized OCR 1-char visual confusion & clipped/repeated-vowel name typos
        assert!(is_identical_latin_text("TAEWOO!", "Jae-woo!"));
        assert!(is_identical_latin_text("TAEWOO!", "Jaewoo!"));
        assert!(is_identical_latin_text("JAEWO..! HAN JAEWOO..!!", "Jae-woo...! Han Jae-woo...!!"));
        assert!(is_identical_latin_text("GU YEW0N", "Gu Yewon"));
        assert!(is_identical_latin_text("AEWOO!", "Jae-woo!"));
        assert!(is_identical_latin_text("lAEWOO!", "Jaewoo!"));

        // Real translations MUST NOT be treated as identical
        assert!(!is_identical_latin_text("WHY?", "Kenapa?"));
        assert!(!is_identical_latin_text("HUH?", "Hah?"));
        assert!(!is_identical_latin_text("HEY.", "Hei."));
        assert!(!is_identical_latin_text("SEX.", "Seks."));
        assert!(!is_identical_latin_text("CAFE", "Kafe"));
        assert!(!is_identical_latin_text("CLUB", "Klub"));
        assert!(!is_identical_latin_text("MUSIC?", "Musik?"));
        assert!(!is_identical_latin_text("SYSTEM", "Sistem"));
        assert!(!is_identical_latin_text("CAMPUS", "Kampus"));
        assert!(!is_identical_latin_text("CAMERA", "Kamera"));
        assert!(!is_identical_latin_text("JACKET", "Jaket"));
        assert!(!is_identical_latin_text("MOMENT", "Momen"));
        assert!(!is_identical_latin_text("ROMANTIC", "Romantis"));
        assert!(!is_identical_latin_text("서아", "Seo-ah"));
        assert!(!is_identical_latin_text("재우!", "Jae-woo!"));
        assert!(!is_identical_latin_text("왜.", "Kenapa?"));
    }
}
