use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Direct Rust port of production `pronoun_policy.py`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PronounPolicy {
    pub pronouns: String,
    pub locked: bool,
    pub allow_slang: bool,
    #[serde(default)]
    pub instruction: String,
}

impl Default for PronounPolicy {
    fn default() -> Self {
        Self {
            pronouns: "aku/kamu".to_string(),
            locked: true,
            allow_slang: false,
            instruction: "Gunakan aku/kamu; jangan campur gue/lo tanpa alasan cerita.".to_string(),
        }
    }
}

fn any_form_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:saya|gue|gua|gw|kau|engkau|anda|lo|lu)\b").unwrap())
}

fn slang_form_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:gue|gua|gw|lo|lu)\b").unwrap())
}

fn attached_kau_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(kau)(lihat|bawa|beri|bilang|katakan|lakukan|miliki|dapat|inginkan|pikir|tahu|kenal|temui|pilih|beli|jual|buat|ambil|terima|cari|maksud)\w*\b",
        )
        .unwrap()
    })
}

fn is_sentence_start(text: &str, byte_idx: usize) -> bool {
    let prefix = &text[..byte_idx];
    let trimmed = prefix.trim_end();
    if trimmed.is_empty() {
        return true;
    }
    matches!(
        trimmed.chars().last(),
        Some('.' | '!' | '?' | '\n' | '"' | '\'' | '—' | '…' | ':')
    )
}

fn is_public_notice_text(text: &str) -> bool {
    let lc = text.to_ascii_lowercase();
    lc.contains("polisi selalu")
        || lc.contains("dilarang")
        || lc.contains("layanan ")
        || lc.contains("pelanggan")
        || lc.contains("harap ")
        || lc.contains("mohon perhatian")
}

fn match_case_at(source: &str, target: &str, sentence_start: bool) -> String {
    if source.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
        return target.to_uppercase();
    }
    // Only capitalize replacement if it sits at the start of a sentence (never turn mid-sentence
    // Indonesian title-case `"di dekat Anda"` into `"di dekat Kamu"`!).
    if sentence_start && source.chars().next().is_some_and(|c| c.is_uppercase()) {
        let mut chars = target.chars();
        if let Some(first) = chars.next() {
            return first.to_uppercase().collect::<String>() + chars.as_str();
        }
    }
    target.to_string()
}

pub fn normalize_pronouns(text: &str, policy: Option<&PronounPolicy>) -> String {
    let explicit = policy.is_some_and(|p| p.pronouns == "aku/kamu" && p.locked);
    let allow_slang = policy.is_some_and(|p| p.allow_slang);
    let public_notice = is_public_notice_text(text);

    let replaced = if explicit {
        any_form_re()
            .replace_all(text, |caps: &Captures<'_>| {
                let m = caps.get(0).unwrap();
                let raw = m.as_str();
                let lc = raw.to_ascii_lowercase();
                if public_notice && lc == "anda" {
                    return raw.to_string();
                }
                let is_slang = matches!(lc.as_str(), "gue" | "gua" | "gw" | "lo" | "lu");
                if allow_slang && is_slang {
                    return raw.to_string();
                }
                let target = if matches!(lc.as_str(), "saya" | "gue" | "gua" | "gw") {
                    "aku"
                } else {
                    "kamu"
                };
                match_case_at(raw, target, is_sentence_start(text, m.start()))
            })
            .into_owned()
    } else {
        slang_form_re()
            .replace_all(text, |caps: &Captures<'_>| {
                let m = caps.get(0).unwrap();
                let raw = m.as_str();
                if allow_slang {
                    return raw.to_string();
                }
                let lc = raw.to_ascii_lowercase();
                let target = if matches!(lc.as_str(), "gue" | "gua" | "gw") {
                    "aku"
                } else {
                    "kamu"
                };
                match_case_at(raw, target, is_sentence_start(text, m.start()))
            })
            .into_owned()
    };

    attached_kau_re()
        .replace_all(&replaced, |caps: &Captures<'_>| {
            let m = caps.get(0).unwrap();
            let full = m.as_str();
            let prefix = &caps[1];
            let rest = &full[prefix.len()..];
            let sent_start = is_sentence_start(&replaced, m.start());
            format!("{} {}", match_case_at(prefix, "kamu", sent_start), rest)
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_slang_and_locked_pronouns() {
        let locked = PronounPolicy::default();
        assert_eq!(
            normalize_pronouns("Gue bilang ke lo, saya tidak tahu.", Some(&locked)),
            "Aku bilang ke kamu, aku tidak tahu."
        );
        assert_eq!(
            normalize_pronouns("KAU BILANG BEGITU?", Some(&locked)),
            "KAMU BILANG BEGITU?"
        );
        assert_eq!(
            normalize_pronouns("Apa yang kaulihat tadi?", Some(&locked)),
            "Apa yang kamu lihat tadi?"
        );
        // Mid-sentence title-case "Anda" must become lowercase "kamu", never "Kamu"!
        assert_eq!(
            normalize_pronouns("Aku percaya pada Anda.", Some(&locked)),
            "Aku percaya pada kamu."
        );
        // Public notice keeps formal "Anda" untouched
        assert_eq!(
            normalize_pronouns("Polisi selalu ada di dekat Anda.", Some(&locked)),
            "Polisi selalu ada di dekat Anda."
        );
    }

    #[test]
    fn unlocked_leaves_formal_saya_alone() {
        assert_eq!(
            normalize_pronouns("Saya harap lo mengerti.", None),
            "Saya harap kamu mengerti."
        );
    }
}
