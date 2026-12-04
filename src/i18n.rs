//! Desktop UI language resolution (`zh` / `en`).
//!
//! One rule everywhere: an explicit `language` setting in `config.toml` wins; otherwise the desktop follows the OS
//! locale (Chinese when the system's preferred language starts with `zh`, else English).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    pub const fn is_en(self) -> bool {
        matches!(self, Self::En)
    }

    /// Parses an explicit config/RPC value (`"zh"` or `"en"`).
    pub fn parse_exact(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh-hans" => Some(Self::Zh),
            "en" | "en-us" => Some(Self::En),
            _ => None,
        }
    }

    /// Picks `zh` or `en` by this language.
    #[inline]
    pub fn pick<T>(self, zh: T, en: T) -> T {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }
}

impl std::fmt::Display for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Maps any BCP-47 / POSIX locale tag (e.g. `zh-Hans-CN`, `zh_CN.UTF-8`, `en-US`, `ja-JP`) to a supported desktop
/// language: Chinese tags map to `Zh`, all other non-empty tags (except bare `C` / `POSIX`) map to `En`.
pub fn parse_locale(tag: &str) -> Option<Lang> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    let primary = trimmed.split(['.', '@', '_', '-']).next().unwrap_or_default().to_ascii_lowercase();
    match primary.as_str() {
        "" | "c" | "posix" => None,
        "zh" => Some(Lang::Zh),
        _ => Some(Lang::En),
    }
}

/// Resolves the active desktop language: configured override first, then system locale.
pub fn resolve(configured: Option<Lang>) -> Lang {
    configured.unwrap_or_else(system_lang)
}

/// Detects the current machine's OS language preference.
///
/// In unit tests, defaults to `Lang::Zh` unless overridden via [`with_system_lang`] so existing assertions stay
/// deterministic across Chinese and English CI runners.
pub fn system_lang() -> Lang {
    #[cfg(test)]
    if let Some(lang) = TEST_SYSTEM_LANG.with(|cell| cell.get()) {
        return lang;
    }
    #[cfg(test)]
    {
        Lang::Zh
    }
    #[cfg(not(test))]
    {
        if let Ok(val) = std::env::var("PEERLY_LANG")
            && let Some(lang) = parse_locale(&val)
        {
            return lang;
        }
        #[cfg(target_os = "macos")]
        if let Some(lang) = macos_preferred_lang() {
            return lang;
        }
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(key)
                && let Some(lang) = parse_locale(&val)
            {
                return lang;
            }
        }
        Lang::En
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn macos_preferred_lang() -> Option<Lang> {
    let preferred = objc2_foundation::NSLocale::preferredLanguages();
    for i in 0..preferred.count() {
        let tag = preferred.objectAtIndex(i).to_string();
        if let Some(lang) = parse_locale(&tag) {
            return Some(lang);
        }
    }
    None
}

#[cfg(test)]
thread_local! {
    static TEST_SYSTEM_LANG: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn with_system_lang<R>(lang: Lang, f: impl FnOnce() -> R) -> R {
    let prev = TEST_SYSTEM_LANG.with(|cell| cell.replace(Some(lang)));
    struct Reset(Option<Lang>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_SYSTEM_LANG.with(|cell| cell.set(self.0));
        }
    }
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_locale_maps_chinese_and_non_chinese_tags() {
        for tag in ["zh", "zh-Hans", "zh-Hans-CN", "zh-Hant-TW", "zh_CN.UTF-8", "ZH-cn"] {
            assert_eq!(parse_locale(tag), Some(Lang::Zh), "{tag}");
        }
        for tag in ["en", "en-US", "en_GB.UTF-8", "ja-JP", "fr_FR"] {
            assert_eq!(parse_locale(tag), Some(Lang::En), "{tag}");
        }
        for tag in ["", "   ", "C", "POSIX", "C.UTF-8"] {
            assert_eq!(parse_locale(tag), None, "{tag}");
        }
    }

    #[test]
    fn configured_language_overrides_system_locale() {
        with_system_lang(Lang::En, || {
            assert_eq!(resolve(None), Lang::En);
            assert_eq!(resolve(Some(Lang::Zh)), Lang::Zh);
        });
        with_system_lang(Lang::Zh, || {
            assert_eq!(resolve(None), Lang::Zh);
            assert_eq!(resolve(Some(Lang::En)), Lang::En);
        });
    }
}
