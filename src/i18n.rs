//! The interface in English and German.
//!
//! The English text is the key: `t("Record")`, `tf("{} open", &[&n])`. Errors and status lines are
//! built in English, so that error reports stay readable for everyone, and are translated by
//! [`message`] when they are shown. What has no German text stays English. The table is
//! [`crate::german::TABLE`]; a test there keeps it complete.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::german::TABLE;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    /// The one chosen in Smithy Hub, else German on a German system and English on any other.
    #[default]
    System,
    English,
    German,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::System, Language::English, Language::German];

    pub fn key(self) -> &'static str {
        match self {
            Language::System => "auto",
            Language::English => "en",
            Language::German => "de",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == s)
    }

    fn is_german(self, system: Option<&str>) -> bool {
        match self {
            Language::System => {
                system.is_some_and(|l| l.split(['-', '_', '.']).next().unwrap_or(l).eq_ignore_ascii_case("de"))
            }
            other => other == Language::German,
        }
    }
}

static GERMAN: AtomicBool = AtomicBool::new(false);

/// Choose the language; everything drawn from now on uses it.
pub fn set(language: Language) {
    // The language chosen in Smithy Hub for all apps goes before that of the system.
    let all = crate::settings::suite_dir().and_then(|d| crate::suite::language(&d));
    let system = all.map(str::to_string).or_else(sys_locale::get_locale);
    GERMAN.store(language.is_german(system.as_deref()), Ordering::Relaxed);
}

fn german() -> bool {
    GERMAN.load(Ordering::Relaxed)
}

/// Marks a text that is translated later, where it is shown.
pub const fn key(en: &'static str) -> &'static str {
    en
}

/// A fixed text in the chosen language.
pub fn t(en: &'static str) -> &'static str {
    if german() { lookup(en).unwrap_or(en) } else { en }
}

/// Like [`t`], with `args` in place of each `{}`.
pub fn tf(en: &'static str, args: &[&dyn Display]) -> String {
    fill(t(en), args)
}

/// An error or status line that was built in English.
pub fn message(en: &str) -> String {
    if german() { translate(en) } else { en.to_string() }
}

/// The value that suits the length of the texts.
pub fn pick<T>(en: T, de: T) -> T {
    if german() { de } else { en }
}

/// A formatted number with the decimal sign of the chosen language.
pub fn num(text: String) -> String {
    if german() { text.replace('.', ",") } else { text }
}

fn lookup(en: &str) -> Option<&'static str> {
    static BY_KEY: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| TABLE.iter().copied().collect());
    BY_KEY.get(en).copied()
}

fn fill(text: &str, args: &[&dyn Display]) -> String {
    let mut parts = text.split("{}");
    let mut out = parts.next().unwrap_or_default().to_string();
    let mut args = args.iter();
    for part in parts {
        if let Some(a) = args.next() {
            out += &a.to_string();
        }
        out += part;
    }
    out
}

/// Every line, and every problem joined by "; ", on its own.
fn translate(text: &str) -> String {
    let part = |p: &str| best(p).map_or_else(|| p.to_string(), |(_, de)| de);
    let line = |l: &str| l.split("; ").map(part).collect::<Vec<_>>().join("; ");
    text.split('\n').map(line).collect::<Vec<_>>().join("\n")
}

/// The translation that recognises most of `text`, and how many bytes of it were recognised.
fn best(text: &str) -> Option<(usize, String)> {
    if let Some(de) = lookup(text) {
        return Some((text.len(), de.to_string()));
    }
    let filled = TABLE.iter().filter(|(en, _)| en.contains("{}")).filter_map(|(en, de)| {
        let found = capture(en, text)?.into_iter().map(translate).collect::<Vec<_>>();
        let args: Vec<&dyn Display> = found.iter().map(|f| f as &dyn Display).collect();
        Some((en.len() - 2 * args.len(), fill(de, &args)))
    });
    // "What was tried: why it failed", as errors with a context read.
    let chained = text.split_once(": ").and_then(|(what, why)| {
        let (score, what) = best(what)?;
        Some((score + 2, format!("{what}: {}", translate(why))))
    });
    filled.chain(chained).max_by_key(|(score, _)| *score)
}

/// The parts of `text` in the places of `{}` in `pattern`, if it fits.
fn capture<'a>(pattern: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let (first, rest) = pattern.split_once("{}")?;
    let mut text = text.strip_prefix(first)?;
    let mut found = Vec::new();
    let mut parts = rest.split("{}").peekable();
    while let Some(part) = parts.next() {
        let at = match (parts.peek(), part) {
            (None, "") => text.len(),
            (None, last) => text.strip_suffix(last)?.len(),
            (Some(_), next) => text.find(next)?,
        };
        found.push(&text[..at]);
        text = &text[at + part.len()..];
    }
    found.iter().all(|f| !f.is_empty()).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_system_unless_told_otherwise() {
        for (system, german) in [
            (Some("de"), true),
            (Some("de-AT"), true),
            (Some("de_DE.UTF-8"), true),
            (Some("en-DE"), false),
            (Some("den"), false),
            (Some("C"), false),
            (None, false),
        ] {
            assert_eq!(Language::System.is_german(system), german, "{system:?}");
        }
        assert!(Language::German.is_german(Some("en-US")));
        assert!(!Language::English.is_german(Some("de-DE")));
        for l in Language::ALL {
            assert_eq!(Language::from_key(l.key()), Some(l));
        }
    }

    #[test]
    fn fills_the_places_in_order() {
        assert_eq!(fill("{} of {}", &[&1, &"two"]), "1 of two");
        assert_eq!(fill("no places", &[]), "no places");
    }

    #[test]
    fn captures_only_what_fits() {
        assert_eq!(capture("{}×{} at {}", "3×4 at 5, 6"), Some(vec!["3", "4", "5, 6"]));
        assert_eq!(capture("{} is gone", "a is gone"), Some(vec!["a"]));
        assert_eq!(capture("{} is gone", "a is here"), None);
        assert_eq!(capture("open {}", "open "), None);
    }

    #[test]
    fn built_messages_are_translated_and_raw_output_stays() {
        assert_eq!(translate("Record: no region selected"), "Aufnehmen: kein Bereich ausgewählt");
        assert_eq!(translate("Recorded 00:04 — edit, then save"), "00:04 fertig – bearbeiten, speichern");
        // The longer text wins over "capturing {}".
        assert_eq!(
            translate("capturing first frame: BadMatch (0x8)"),
            "Aufnahme des ersten Bildes: BadMatch (0x8)"
        );
        assert_eq!(
            translate("Recording without the camera: none was found; Mic track lost: device busy: 5"),
            "Aufnahme ohne Kamera: keine gefunden; Mikrofonspur verloren: device busy: 5"
        );
        assert_eq!(translate("Save: /a/b.mp4 no longer exists"), "Speichern: /a/b.mp4 ist nicht mehr vorhanden");
        assert_eq!(translate("Unknown encoder 'x': nope"), "Unknown encoder 'x': nope");
    }
}
