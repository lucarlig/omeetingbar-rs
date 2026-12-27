//! German or English, chosen the way the QML side chooses.

use std::env;
use std::fmt::Display;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::messages::MESSAGES;

static GERMAN: AtomicBool = AtomicBool::new(false);

fn var(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

/// `wanted` is the config's `language`; anything but "de" or "en" defers to the
/// language the service passes in, then to the locale as Qt reads it.
pub fn choose(wanted: &str) {
    let passed = var("OMEETINGBAR_LANG").trim().to_lowercase();
    let german = [wanted, &passed]
        .into_iter()
        .find_map(|word| match word {
            "de" => Some(true),
            "en" => Some(false),
            _ => None,
        })
        .unwrap_or_else(|| {
            let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].map(var);
            is_german(locale.iter().find(|name| !name.is_empty()).map_or("", |name| name), &var("LANGUAGE"))
        });
    GERMAN.store(german, Ordering::Relaxed);
}

fn is_german(locale: &str, language: &str) -> bool {
    let first = language.split(':').next().unwrap_or("").trim();
    let plain = locale.is_empty() || locale == "C" || locale == "POSIX";
    let name = if plain || first.is_empty() { locale } else { first };
    let code = name.split(['_', '-', '.', '@']).next().unwrap_or("");
    code.eq_ignore_ascii_case("de") || code.eq_ignore_ascii_case("deu")
}

/// The message `key` with its %s and %d placeholders filled in order.
pub fn message(key: &str, args: &[&dyn Display]) -> String {
    let Some((_, german, english)) = MESSAGES.iter().find(|(name, ..)| *name == key) else {
        return key.to_string();
    };
    let mut rest = if GERMAN.load(Ordering::Relaxed) { *german } else { *english };
    let mut out = String::new();
    for arg in args {
        let Some(at) = rest.find("%s").into_iter().chain(rest.find("%d")).min() else { break };
        out += &rest[..at];
        out += &arg.to_string();
        rest = &rest[at + 2..];
    }
    out + rest
}

#[macro_export]
macro_rules! msg {
    ($key:literal $(, $arg:expr)*) => { $crate::lang::message($key, &[$(&$arg),*]) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_locale_is_read_like_qt_reads_it() {
        assert!(is_german("de_DE.UTF-8", ""));
        assert!(is_german("en_US.UTF-8", "de:en"));
        assert!(is_german("deu", ""));
        assert!(!is_german("C", "de"));
        assert!(!is_german("de_DE", "en"));
        assert!(!is_german("dev", ""));
        assert!(is_german("de_AT@euro", ":en"));
    }

    #[test]
    fn both_languages_take_the_same_arguments() {
        for (key, german, english) in MESSAGES {
            let kinds = |text: &str| -> Vec<char> {
                text.split('%').skip(1).filter_map(|part| part.chars().next()).collect()
            };
            assert_eq!(kinds(german), kinds(english), "{key}");
        }
    }
}
