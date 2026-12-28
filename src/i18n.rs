//! Native names stay visible even when the current interface is unfamiliar.
//! The English message is the key. Only parse a catalogue when it is used.
use std::{collections::BTreeMap, sync::OnceLock};

type Messages = BTreeMap<String, String>;
pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    json: &'static str,
    cache: OnceLock<Messages>,
}

macro_rules! locale {
    ($code:literal, $name:literal) => {
        Language {
            code: $code,
            name: $name,
            json: include_str!(concat!("locales/", $code, ".json")),
            cache: OnceLock::new(),
        }
    };
}
pub static LANGUAGES: [Language; 20] = [
    Language {
        code: "en",
        name: "English",
        json: "{}",
        cache: OnceLock::new(),
    },
    locale!("et", "Eesti"),
    locale!("ar", "العربية"),
    locale!("de", "Deutsch"),
    locale!("es", "Español"),
    locale!("fr", "Français"),
    locale!("hi", "हिन्दी"),
    locale!("id", "Bahasa Indonesia"),
    locale!("it", "Italiano"),
    locale!("ja", "日本語"),
    locale!("ko", "한국어"),
    locale!("nl", "Nederlands"),
    locale!("pl", "Polski"),
    locale!("pt-BR", "Português (Brasil)"),
    locale!("ru", "Русский"),
    locale!("tr", "Türkçe"),
    locale!("uk", "Українська"),
    locale!("vi", "Tiếng Việt"),
    locale!("zh-CN", "简体中文"),
    locale!("zh-TW", "繁體中文"),
];

impl Language {
    fn messages(&self) -> &Messages {
        self.cache
            .get_or_init(|| serde_json::from_str(self.json).expect("checked language catalogue"))
    }
}
pub fn find(code: &str) -> Option<usize> {
    let code = if code.eq_ignore_ascii_case("zh") {
        "zh-CN"
    } else if code.eq_ignore_ascii_case("pt") {
        "pt-BR"
    } else {
        code
    };
    LANGUAGES
        .iter()
        .position(|l| l.code.eq_ignore_ascii_case(code))
}

pub fn tr(code: &str, text: &str) -> String {
    let Some(index) = find(code).filter(|&i| i != 0) else {
        return text.into();
    };
    let messages = LANGUAGES[index].messages();
    if let Some(value) = messages.get(text) {
        return value.clone();
    }
    if let Some((prefix, detail)) = text.split_once(": ")
        && let Some(value) = messages.get(prefix)
    {
        return format!("{value}: {detail}");
    }
    if let Some(what) = text.strip_suffix(" took too long and was stopped.")
        && let Some(template) = messages.get("{what} took too long and was stopped.")
    {
        return template.replace("{what}", messages.get(what).map_or(what, String::as_str));
    }
    text.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    fn fields(s: &str) -> Vec<&str> {
        let mut fields = s
            .split('{')
            .skip(1)
            .map(|part| part.split_once('}').unwrap().0)
            .collect::<Vec<_>>();
        fields.sort_unstable();
        fields
    }
    #[test]
    fn all_translations_present_and_placeholders_intact() {
        let keys = LANGUAGES[1].messages();
        assert_eq!(keys.len(), 208);
        let mut codes = HashSet::new();
        for lang in &LANGUAGES {
            assert!(codes.insert(lang.code));
            if lang.code == "en" {
                continue;
            }
            let map = lang.messages();
            assert!(keys.keys().eq(map.keys()), "{}", lang.code);
            for (k, v) in map {
                assert!(
                    !v.trim().is_empty() && !v.contains('\0'),
                    "{} {k}",
                    lang.code
                );
                assert_eq!(fields(k), fields(v), "{} {k}", lang.code);
            }
            assert_ne!(tr(lang.code, "Convert to PDF"), "Convert to PDF");
        }
    }
    #[test]
    fn invalid_code_does_not_choose_another_locale() {
        assert_eq!(tr("unknown", "Language"), "Language");
        assert_eq!(tr("et", "Language"), "Keel");
        assert_eq!(find("zh"), find("zh-CN"));
        assert_eq!(find("pt"), find("pt-br"));
        assert_eq!(tr("et", "Name: file.dat"), "Nimi: file.dat");
    }
}
