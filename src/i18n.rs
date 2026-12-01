//! i18n via rust-i18n. Locale files live in locales/*.toml (16 languages).
/// Translate a key to an owned String (t! yields Cow; widgets want owned/&str).
pub fn tr(key: &str) -> String {
    rust_i18n::t!(key).into_owned()
}

/// Pick the language: explicit config override, else system locale, else "en".
// hoisted out of detect_language — the completeness test below
// iterates THE SAME list, so a 17th language cannot silently skip its
// key-parity check (the gettext-fallback bug guard was locale-list local).
pub(crate) const SUPPORTED: [&str; 16] = [
    "en", "de", "fr", "es", "it", "pt", "nl", "pl", "ru", "uk", "tr", "hi", "ar", "zh", "ko", "ja",
];

pub fn detect_language(override_lang: &str) -> &'static str {
    let candidates: Vec<String> = if !override_lang.is_empty() {
        vec![override_lang.to_string()]
    } else {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .map(|v| v.split(['.', '@']).next().unwrap_or("en").replace('_', "-"))
            .collect()
    };
    for c in candidates {
        let base = c.split('-').next().unwrap_or("").to_lowercase();
        if SUPPORTED.contains(&base.as_str()) {
// Leak once per session; languages are a fixed small set.
            return Box::leak(base.into_boxed_str());
        }
    }
    "en"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_are_key_complete() {
// rust-i18n falls back to EN SILENTLY — a missing key in
// one of 16 languages is invisible until a user hits the code path.
// Pin completeness against en.toml instead.
        let read = |l: &str| -> Vec<(String, String)> {
// unwrap_or_default made a DELETED locale file look
// like an empty-but-complete one in some failure modes.
// CWD is not guaranteed cargo test --manifest-path
// CI wrappers — resolve exactly like the rust-i18n macro does.
            std::fs::read_to_string(format!("{}/locales/{l}.toml", env!("CARGO_MANIFEST_DIR")))
                .unwrap_or_else(|e| panic!("locale file locales/{l}.toml unreadable: {e}"))
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                .filter_map(|s| s.split_once('='))
                .map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string()))
                .filter(|(k, _)| !k.is_empty())
                .collect()
        };
        let en = read("en");
        assert!(!en.is_empty());
        let en_keys: std::collections::HashSet<String> = en.iter().map(|(k, _)| k.clone()).collect();
        for loc in crate::i18n::SUPPORTED.iter().filter(|l| **l != "en") {
            let rows = read(loc);
            let have: std::collections::HashSet<String> = rows.iter().map(|(k, _)| k.clone()).collect();
// direction 1: every EN key must exist here (EN is the fallback,
// a gap renders EN text to a user who reads this language).
            let missing: Vec<&String> = en.iter().map(|(k, _)| k).filter(|k| !have.contains(*k)).collect();
            assert!(missing.is_empty(), "{loc} missing {} keys: {:?}", missing.len(), &missing[..missing.len().min(8)]);
// direction 2: a key that exists ONLY here is dead weight rust-i18n
// never looks up (callers reference EN keys); it also hides a typo in
// the shared key name — the pair then silently falls back to EN.
            let extra: Vec<&String> = rows.iter().map(|(k, _)| k).filter(|k| !en_keys.contains(*k)).collect();
            assert!(extra.is_empty(), "{loc} has {} keys EN does not (typo or dead entry): {:?}", extra.len(), &extra[..extra.len().min(8)]);
// an empty value PARITIES the key list but renders nothing
// a translated string vanishing from the UI with no missing-key signal.
            let empty: Vec<&String> = rows.iter().filter(|(_, v)| v.is_empty()).map(|(k, _)| k).collect();
            assert!(empty.is_empty(), "{loc} has {} EMPTY values: {:?}", empty.len(), &empty[..empty.len().min(8)]);
        }
    }

    #[test]
    fn override_wins() {
        assert_eq!(detect_language("de"), "de");
    }

    #[test]
    fn unknown_falls_back() {
        assert_eq!(detect_language("xx-XX"), "en");
        assert_eq!(detect_language("zz"), "en");
    }
}
