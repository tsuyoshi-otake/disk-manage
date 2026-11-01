//! The UI language (#64), the same rule as the CLIs' `partmove::lang`:
//! `DISK_MANAGE_LANG=ja|en`, else the Windows display language (Japanese -> ja,
//! anything else -> en). `init` exports the result in `DISK_MANAGE_LANG` so every
//! CLI the GUI starts speaks the same language as the window.

use std::sync::atomic::{AtomicBool, Ordering};

pub const ENV: &str = "DISK_MANAGE_LANG";
const LANG_JAPANESE: u16 = 0x11;

static EN: AtomicBool = AtomicBool::new(false);

#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

pub fn choose(env: Option<&str>, ui_langid: u16) -> &'static str {
    match env.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v.starts_with("ja") => "ja",
        Some(v) if v.starts_with("en") => "en",
        _ if ui_langid & 0x3ff == LANG_JAPANESE => "ja",
        _ => "en",
    }
}

/// Call before any thread starts: it sets a process environment variable.
pub fn init() -> &'static str {
    let ui = unsafe { GetUserDefaultUILanguage() };
    let l = choose(std::env::var(ENV).ok().as_deref(), ui);
    EN.store(l == "en", Ordering::Relaxed);
    std::env::set_var(ENV, l);
    l
}

pub fn en() -> bool {
    EN.load(Ordering::Relaxed)
}

pub fn t(ja: &'static str, en: &'static str) -> &'static str {
    if self::en() {
        en
    } else {
        ja
    }
}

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
    fn choose_matches_the_cli_rule() {
        assert_eq!(choose(Some("en"), 0x0411), "en");
        assert_eq!(choose(Some("JA"), 0x0409), "ja");
        assert_eq!(choose(Some("de"), 0x0411), "ja");
        assert_eq!(choose(None, 0x0411), "ja");
        assert_eq!(choose(None, 0x0409), "en");
    }
}
