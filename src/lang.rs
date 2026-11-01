//! The message language (#64): Japanese or English, chosen once at startup.
//!
//! `DISK_MANAGE_LANG=ja|en` wins; otherwise the user's Windows display language
//! (Japanese -> ja, anything else -> en). The GUI sets the variable for the CLIs
//! it starts, so both always agree. The default before `init` is Japanese, which
//! keeps the unit tests independent of the host's language.
//!
//! Only human-readable text is translated. Check ids, JSON keys and `code`
//! values never change with the language.

use std::sync::atomic::{AtomicBool, Ordering};

pub const ENV: &str = "DISK_MANAGE_LANG";

/// Windows primary language id for Japanese (LANG_JAPANESE).
const LANG_JAPANESE: u16 = 0x11;

static EN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Ja,
    En,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Ja => "ja",
            Lang::En => "en",
        }
    }
}

/// The language for an env value (if any) and a Windows UI LANGID.
pub fn choose(env: Option<&str>, ui_langid: u16) -> Lang {
    match env.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v.starts_with("ja") => Lang::Ja,
        Some(v) if v.starts_with("en") => Lang::En,
        _ if ui_langid & 0x3ff == LANG_JAPANESE => Lang::Ja,
        _ => Lang::En,
    }
}

pub fn set(l: Lang) {
    EN.store(l == Lang::En, Ordering::Relaxed);
}

/// Picks the language from the environment and the given UI LANGID.
pub fn init(ui_langid: u16) -> Lang {
    let l = choose(std::env::var(ENV).ok().as_deref(), ui_langid);
    set(l);
    l
}

pub fn current() -> Lang {
    if EN.load(Ordering::Relaxed) { Lang::En } else { Lang::Ja }
}

pub fn en() -> bool {
    current() == Lang::En
}

/// A fixed message in both languages.
pub fn t(ja: &'static str, en: &'static str) -> &'static str {
    if self::en() { en } else { ja }
}

/// `tr!("ja {x}", "en {x}")`: `format!` in the current language. Both literals
/// may capture the same variables.
#[macro_export]
macro_rules! tr {
    ($ja:tt, $en:tt $(, $arg:expr)* $(,)?) => {
        if $crate::lang::en() { format!($en $(, $arg)*) } else { format!($ja $(, $arg)*) }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_env_then_ui_language() {
        assert_eq!(choose(Some("en"), 0x0411), Lang::En);
        assert_eq!(choose(Some("EN-us"), 0x0411), Lang::En);
        assert_eq!(choose(Some("ja"), 0x0409), Lang::Ja);
        assert_eq!(choose(Some(" ja-JP "), 0x0409), Lang::Ja);
        assert_eq!(choose(Some("fr"), 0x0411), Lang::Ja);
        assert_eq!(choose(Some(""), 0x0409), Lang::En);
        assert_eq!(choose(None, 0x0411), Lang::Ja);
        assert_eq!(choose(None, 0x0409), Lang::En);
        assert_eq!(choose(None, 0x0809), Lang::En);
        assert_eq!(choose(None, 0x0000), Lang::En);
    }

    #[test]
    fn tr_captures_in_both_languages() {
        let n = 3;
        assert_eq!(current(), Lang::Ja);
        assert_eq!(tr!("{n} 件", "{n} items"), "3 件");
        assert_eq!(tr!("{} 件", "{} items", n + 1), "4 件");
        assert_eq!(t("はい", "yes"), "はい");
        assert_eq!(Lang::En.code(), "en");
    }
}
