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

fn match_case(source: &str, target: &str) -> String {
    if source.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
        return target.to_uppercase();
    }
    if source.chars().next().is_some_and(|c| c.is_uppercase()) {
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

    let replaced = if explicit {
        any_form_re()
            .replace_all(text, |caps: &Captures<'_>| {
                let raw = &caps[0];
                let lc = raw.to_ascii_lowercase();
                let is_slang = matches!(lc.as_str(), "gue" | "gua" | "gw" | "lo" | "lu");
                if allow_slang && is_slang {
                    return raw.to_string();
                }
                let target = if matches!(lc.as_str(), "saya" | "gue" | "gua" | "gw") {
                    "aku"
                } else {
                    "kamu"
                };
                match_case(raw, target)
            })
            .into_owned()
    } else {
        slang_form_re()
            .replace_all(text, |caps: &Captures<'_>| {
                let raw = &caps[0];
                if allow_slang {
                    return raw.to_string();
                }
                let lc = raw.to_ascii_lowercase();
                let target = if matches!(lc.as_str(), "gue" | "gua" | "gw") {
                    "aku"
                } else {
                    "kamu"
                };
                match_case(raw, target)
            })
            .into_owned()
    };

    attached_kau_re()
        .replace_all(&replaced, |caps: &Captures<'_>| {
            let full = &caps[0];
            let prefix = &caps[1];
            let rest = &full[prefix.len()..];
            format!("{} {}", match_case(prefix, "kamu"), rest)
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
    }

    #[test]
    fn unlocked_leaves_formal_saya_alone() {
        assert_eq!(
            normalize_pronouns("Saya harap lo mengerti.", None),
            "Saya harap kamu mengerti."
        );
    }
}
