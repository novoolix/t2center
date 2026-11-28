//! i18n via rust-i18n. Locale files live in locales/*.toml (16 languages).
/// Translate a key to an owned String (t! yields Cow; widgets want owned/&str).
pub fn tr(key: &str) -> String {
    rust_i18n::t!(key).into_owned()
}

/// Pick the language: explicit config override, else system locale, else "en".
pub fn detect_language(override_lang: &str) -> &'static str {
    const SUPPORTED: [&str; 16] = [
        "en", "de", "fr", "es", "it", "pt", "nl", "pl", "ru", "uk", "tr", "hi", "ar", "zh", "ko", "ja",
    ];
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
    fn override_wins() {
        assert_eq!(detect_language("de"), "de");
    }

    #[test]
    fn unknown_falls_back() {
        assert_eq!(detect_language("xx-XX"), "en");
        assert_eq!(detect_language("zz"), "en");
    }
}
