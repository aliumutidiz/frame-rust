//! Tiny hand-rolled runtime lookup for embedded UI translation catalogs (`zh-CN`, `tr`, `es`, `ar`,
//! `fa`, `fr`, `vi`, and `ru`).
//!
//! English remains the default and fallback language: [`tr`] only reads an embedded JSON catalog
//! when the selected language matches one of the bundled translations, and callers always supply
//! the English fallback text.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::protocol::{AR_JSON, ES_JSON, FA_JSON, FR_JSON, RU_JSON, TR_JSON, VI_JSON, ZH_CN_JSON};

fn zh_cn_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(ZH_CN_JSON).unwrap_or_default())
}

fn tr_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(TR_JSON).unwrap_or_default())
}

fn es_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(ES_JSON).unwrap_or_default())
}

fn ar_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(AR_JSON).unwrap_or_default())
}

fn fa_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(FA_JSON).unwrap_or_default())
}

fn fr_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(FR_JSON).unwrap_or_default())
}

fn vi_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(VI_JSON).unwrap_or_default())
}

fn ru_catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(RU_JSON).unwrap_or_default())
}

/// Looks up `key` in the catalog for `language`; returns `None` for English or missing keys.
#[must_use]
pub fn tr(language: &str, key: &str) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if let Some(text) = linux_text(language, key) {
        return Some(text);
    }
    match language {
        "zh-CN" => zh_cn_catalog().get(key).map(String::as_str),
        "tr" => tr_catalog().get(key).map(String::as_str),
        "es" => es_catalog().get(key).map(String::as_str),
        "ar" => ar_catalog().get(key).map(String::as_str),
        "fa" => fa_catalog().get(key).map(String::as_str),
        "fr" => fr_catalog().get(key).map(String::as_str),
        "vi" => vi_catalog().get(key).map(String::as_str),
        "ru" => ru_catalog().get(key).map(String::as_str),
        _ => None,
    }
}

/// Linux wording: the `linux.<key>` catalog entry, or the English override below.
#[cfg(target_os = "linux")]
fn linux_text(language: &str, key: &str) -> Option<&'static str> {
    let catalog = match language {
        "zh-CN" => zh_cn_catalog(),
        "tr" => tr_catalog(),
        "fa" => fa_catalog(),
        "fr" => fr_catalog(),
        "vi" => vi_catalog(),
        "ru" => ru_catalog(),
        _ => {
            return match key {
                "toast.autostartEnabled" => Some("Start at login enabled"),
                "toast.autostartDisabled" => Some("Start at login disabled"),
                _ => None,
            };
        }
    };
    catalog.get(&format!("linux.{key}")).map(String::as_str)
}

/// Returns the localized string for `key`, falling back to the provided English `fallback`.
#[must_use]
pub fn tr_or<'a>(language: &str, key: &str, fallback: &'a str) -> &'a str {
    tr(language, key).unwrap_or(fallback)
}

/// Looks up `key` and replaces simple `{name}` placeholders from `args`.
#[must_use]
pub fn tr_fmt(language: &str, key: &str, fallback: &str, args: &[(&str, &str)]) -> String {
    let mut out = tr_or(language, key, fallback).to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanish_catalog_resolves_and_preserves_placeholders() {
        assert_eq!(tr("es", "tray.exit"), Some("Salir"));
        assert_eq!(tr_or("es", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "es",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (En pausa)"
        );
        for key in zh_cn_catalog().keys() {
            assert!(tr("es", key).is_some(), "missing Spanish key: {key}");
        }
    }

    #[test]
    fn russian_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("ru", "tray.exit"), Some("Выход"));
        for (key, text) in tr_catalog() {
            let russian = ru_catalog().get(key).map(String::as_str);
            assert!(russian.is_some(), "missing Russian key: {key}");
            assert_eq!(
                placeholders(russian.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
    }

    #[test]
    fn french_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("fr", "tray.exit"), Some("Quitter"));
        assert_eq!(tr_or("fr", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "fr",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (En pause)"
        );
        // Persian is the catalog that has every key.
        for (key, text) in fa_catalog() {
            let french = fr_catalog().get(key).map(String::as_str);
            assert!(french.is_some(), "missing French key: {key}");
            assert_eq!(
                placeholders(french.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
        for key in fr_catalog().keys() {
            assert!(fa_catalog().contains_key(key), "unknown French key: {key}");
        }
    }

    #[test]
    fn vietnamese_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("vi", "tray.exit"), Some("Thoát"));
        assert_eq!(tr_or("vi", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "vi",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (Đã tạm dừng)"
        );
        // Persian is the catalog that has every key.
        for (key, text) in fa_catalog() {
            let vietnamese = vi_catalog().get(key).map(String::as_str);
            assert!(vietnamese.is_some(), "missing Vietnamese key: {key}");
            assert_eq!(
                placeholders(vietnamese.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
        for key in vi_catalog().keys() {
            assert!(fa_catalog().contains_key(key), "unknown Vietnamese key: {key}");
        }
    }

    #[test]
    fn english_uses_fallback_and_bundled_catalogs_resolve() {
        assert_eq!(tr("en", "tray.exit"), None);
        assert_eq!(tr_or("en", "tray.exit", "Exit"), "Exit");
        assert_eq!(tr("zh-CN", "tray.exit"), Some("退出"));
        assert_eq!(tr("tr", "tray.exit"), Some("Çıkış"));
        assert_eq!(
            tr_fmt(
                "zh-CN",
                "tray.tooltip",
                "frame-rust — {title}",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora"
        );
        assert_eq!(
            tr_fmt(
                "tr",
                "tray.tooltipPaused",
                "frame-rust — {title} (Paused)",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (Duraklatıldı)"
        );

        let missing: Vec<&String> = zh_cn_catalog()
            .keys()
            .filter(|k| !tr_catalog().contains_key(*k))
            .collect();
        assert!(
            missing.is_empty(),
            "Turkish catalog missing keys from zh-CN: {missing:?}"
        );
        let missing: Vec<&String> = tr_catalog()
            .keys()
            .filter(|k| !zh_cn_catalog().contains_key(*k))
            .collect();
        assert!(
            missing.is_empty(),
            "zh-CN catalog missing keys from Turkish: {missing:?}"
        );
    }

    #[test]
    fn persian_catalog_has_every_key_and_placeholder() {
        fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
            text.split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect()
        }
        assert_eq!(tr("fa", "tray.exit"), Some("خروج"));
        assert_eq!(tr_or("fa", "missing.key", "Fallback"), "Fallback");
        assert_eq!(
            tr_fmt(
                "fa",
                "tray.tooltipPaused",
                "fallback",
                &[("title", "Aurora")]
            ),
            "frame-rust — Aurora (متوقف موقت)"
        );
        for (key, text) in ru_catalog() {
            let persian = fa_catalog().get(key).map(String::as_str);
            assert!(persian.is_some(), "missing Persian key: {key}");
            assert_eq!(
                placeholders(persian.unwrap_or_default()),
                placeholders(text),
                "{key}"
            );
        }
    }

    #[test]
    fn every_catalog_names_the_wallpaper_engine_property_keys() {
        for (language, catalog) in [
            ("zh-CN", zh_cn_catalog()),
            ("tr", tr_catalog()),
            ("es", es_catalog()),
            ("ar", ar_catalog()),
            ("fa", fa_catalog()),
            ("fr", fr_catalog()),
            ("vi", vi_catalog()),
            ("ru", ru_catalog()),
        ] {
            assert!(
                catalog.contains_key("prop.schemeColor"),
                "{language} catalog misses prop.schemeColor"
            );
        }
    }
}
