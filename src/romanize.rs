//! Offline romanization for lyrics.
//!
//! Japanese uses [sabiyomi], which bundles the IPADIC dictionary through
//! `lindera`, so kanji are read as Japanese rather than copied through.
//! Korean, Cyrillic and Greek are transliterated with compact built-in tables.
//! Everything runs on a worker thread; the UI only ever reads its cache.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;

use sabiyomi::{kana, LongVowels, Options, RomajiSystem, Sabiyomi, Target};

/// The writing system a line is mostly written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Latin,
    Japanese,
    Korean,
    Cyrillic,
    Greek,
    /// Han characters without kana: could be Chinese, so no guessing.
    Han,
    Other,
}

impl Script {
    pub fn needs_romanization(self) -> bool {
        matches!(self, Self::Japanese | Self::Korean | Self::Cyrillic | Self::Greek)
    }
}

pub fn detect(text: &str) -> Script {
    let mut kana_found = false;
    let mut han = false;
    let mut hangul = false;
    let mut cyrillic = false;
    let mut greek = false;

    for ch in text.chars() {
        if kana::is_kana(ch) {
            kana_found = true;
        } else if kana::is_kanji(ch) {
            han = true;
        } else if matches!(ch, '\u{1100}'..='\u{11ff}' | '\u{ac00}'..='\u{d7a3}') {
            hangul = true;
        } else if matches!(ch, '\u{0400}'..='\u{04ff}') {
            cyrillic = true;
        } else if matches!(ch, '\u{0370}'..='\u{03ff}' | '\u{1f00}'..='\u{1fff}') {
            greek = true;
        }
    }

    if kana_found {
        Script::Japanese
    } else if hangul {
        Script::Korean
    } else if cyrillic {
        Script::Cyrillic
    } else if greek {
        Script::Greek
    } else if han {
        Script::Han
    } else if text.chars().any(|ch| ch.is_alphabetic()) {
        Script::Latin
    } else {
        Script::Other
    }
}

fn romaji_options() -> Options {
    Options {
        to: Target::Romaji,
        system: RomajiSystem::Hepburn,
        // Plain ASCII long vowels keep every romaji line renderable in the
        // bundled fonts: toukyou instead of tōkyō.
        long_vowels: Some(LongVowels::Spelled),
        ..Options::default()
    }
}

/// Holds the (lazily loaded) Japanese dictionary. Reuse one instance.
pub struct Romanizer {
    japanese: OnceLock<Option<Sabiyomi>>,
}

impl Default for Romanizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Romanizer {
    pub fn new() -> Self {
        Self {
            japanese: OnceLock::new(),
        }
    }

    fn japanese(&self) -> Option<&Sabiyomi> {
        self.japanese
            .get_or_init(|| Sabiyomi::new().ok())
            .as_ref()
    }

    /// Romanizes one line, or returns `None` when the line is already Latin or
    /// the script is unsupported.
    pub fn line(&self, text: &str) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }

        let script = detect(trimmed);
        if !script.needs_romanization() {
            return None;
        }

        let converted = match script {
            Script::Japanese => match self.japanese() {
                Some(japanese) => japanese.convert(trimmed, &romaji_options()).ok()?,
                None => kana::to_romaji(trimmed, RomajiSystem::Hepburn),
            },
            Script::Korean => hangul_to_latin(trimmed),
            Script::Cyrillic => transliterate(trimmed, &CYRILLIC),
            Script::Greek => transliterate(trimmed, &GREEK),
            _ => return None,
        };

        let converted = collapse_spaces(&converted);
        if converted.is_empty()
            || converted == trimmed
            || !converted.chars().any(|ch| ch.is_ascii_alphanumeric())
        {
            return None;
        }
        Some(converted)
    }
}

fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = false;
    for ch in text.chars() {
        if ch == ' ' {
            if !last_space {
                out.push(ch);
            }
            last_space = true;
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

// ---------------------------------------------------------------------------
// Korean (Revised Romanization, without the assimilation rules)
// ---------------------------------------------------------------------------

const HANGUL_INITIAL: [&str; 19] = [
    "g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p",
    "h",
];

const HANGUL_MEDIAL: [&str; 21] = [
    "a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we",
    "wi", "yu", "eu", "ui", "i",
];

const HANGUL_FINAL: [&str; 28] = [
    "", "k", "k", "ks", "n", "nj", "nh", "t", "l", "lk", "lm", "lb", "ls", "lt", "lp", "lh", "m",
    "p", "ps", "t", "t", "ng", "t", "t", "k", "t", "p", "h",
];

fn hangul_to_latin(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if (0xac00..=0xd7a3).contains(&code) {
            let index = (code - 0xac00) as usize;
            out.push_str(HANGUL_INITIAL[index / 588]);
            out.push_str(HANGUL_MEDIAL[(index % 588) / 28]);
            out.push_str(HANGUL_FINAL[index % 28]);
        } else {
            out.push(ch);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Cyrillic and Greek
// ---------------------------------------------------------------------------

fn transliterate(text: &str, table: &[(char, &'static str)]) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        match table.iter().find(|(from, _)| *from == lower) {
            Some((_, latin)) => {
                if ch.is_uppercase() {
                    let mut chars = latin.chars();
                    if let Some(first) = chars.next() {
                        out.extend(first.to_uppercase());
                        out.push_str(chars.as_str());
                    }
                } else {
                    out.push_str(latin);
                }
            }
            None => out.push(ch),
        }
    }
    out
}

const CYRILLIC: [(char, &str); 44] = [
    ('а', "a"),
    ('б', "b"),
    ('в', "v"),
    ('г', "g"),
    ('д', "d"),
    ('е', "e"),
    ('ё', "yo"),
    ('ж', "zh"),
    ('з', "z"),
    ('и', "i"),
    ('й', "y"),
    ('к', "k"),
    ('л', "l"),
    ('м', "m"),
    ('н', "n"),
    ('о', "o"),
    ('п', "p"),
    ('р', "r"),
    ('с', "s"),
    ('т', "t"),
    ('у', "u"),
    ('ф', "f"),
    ('х', "kh"),
    ('ц', "ts"),
    ('ч', "ch"),
    ('ш', "sh"),
    ('щ', "shch"),
    ('ъ', ""),
    ('ы', "y"),
    ('ь', ""),
    ('э', "e"),
    ('ю', "yu"),
    ('я', "ya"),
    ('і', "i"),
    ('ї', "yi"),
    ('є', "ye"),
    ('ґ', "g"),
    ('ў', "u"),
    ('ђ', "dj"),
    ('ј', "j"),
    ('љ', "lj"),
    ('њ', "nj"),
    ('ћ', "c"),
    ('џ', "dz"),
];

const GREEK: [(char, &str); 36] = [
    ('α', "a"),
    ('ά', "a"),
    ('β', "v"),
    ('γ', "g"),
    ('δ', "d"),
    ('ε', "e"),
    ('έ', "e"),
    ('ζ', "z"),
    ('η', "i"),
    ('ή', "i"),
    ('θ', "th"),
    ('ι', "i"),
    ('ί', "i"),
    ('ϊ', "i"),
    ('ΐ', "i"),
    ('κ', "k"),
    ('λ', "l"),
    ('μ', "m"),
    ('ν', "n"),
    ('ξ', "x"),
    ('ο', "o"),
    ('ό', "o"),
    ('π', "p"),
    ('ρ', "r"),
    ('σ', "s"),
    ('ς', "s"),
    ('τ', "t"),
    ('υ', "y"),
    ('ύ', "y"),
    ('ϋ', "y"),
    ('ΰ', "y"),
    ('φ', "f"),
    ('χ', "ch"),
    ('ψ', "ps"),
    ('ω', "o"),
    ('ώ', "o"),
];

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// One batch of lines to romanize. `key` lets the UI drop stale answers.
#[derive(Debug, Clone)]
pub struct RomanizeRequest {
    pub key: String,
    pub lines: Vec<String>,
}

#[derive(Debug)]
pub struct RomanizeResult {
    pub key: String,
    pub romanized: HashMap<String, String>,
}

pub fn spawn_worker() -> (Sender<RomanizeRequest>, Receiver<RomanizeResult>) {
    let (request_tx, request_rx) = channel::<RomanizeRequest>();
    let (result_tx, result_rx) = channel::<RomanizeResult>();

    std::thread::Builder::new()
        .name("synthism-romaji".into())
        .spawn(move || {
            let romanizer = Romanizer::new();
            let mut cache: HashMap<String, Option<String>> = HashMap::new();

            while let Ok(request) = request_rx.recv() {
                let mut romanized = HashMap::new();
                let mut seen = HashSet::new();
                for line in &request.lines {
                    if !seen.insert(line.as_str()) {
                        continue;
                    }
                    let value = cache
                        .entry(line.clone())
                        .or_insert_with(|| romanizer.line(line))
                        .clone();
                    if let Some(value) = value {
                        romanized.insert(line.clone(), value);
                    }
                }
                if result_tx
                    .send(RomanizeResult {
                        key: request.key,
                        romanized,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .ok();

    (request_tx, result_rx)
}

/// Blocking helper for the CLI and tests.
pub fn romanize_lines(lines: &[String]) -> HashMap<String, String> {
    let romanizer = Romanizer::new();
    lines
        .iter()
        .filter_map(|line| romanizer.line(line).map(|value| (line.clone(), value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn romanizer() -> Romanizer {
        Romanizer::new()
    }

    #[test]
    fn detects_scripts() {
        assert_eq!(detect("Hello world"), Script::Latin);
        assert_eq!(detect("だって答えが無いからさ"), Script::Japanese);
        assert_eq!(detect("사랑해"), Script::Korean);
        assert_eq!(detect("Привет"), Script::Cyrillic);
        assert_eq!(detect("Καλημέρα"), Script::Greek);
        assert_eq!(detect("東京"), Script::Han);
        assert_eq!(detect("123 !?"), Script::Other);
    }

    #[test]
    fn latin_lines_are_left_alone() {
        assert_eq!(romanizer().line("just english words"), None);
        assert_eq!(romanizer().line(""), None);
    }

    #[test]
    fn japanese_kana_and_kanji_are_romanized() {
        let line = romanizer()
            .line("だって答えが無いからさ")
            .expect("japanese line should romanize");
        assert!(line.starts_with("datte"), "got {line}");
        assert!(line.is_ascii(), "romaji should be ASCII, got {line}");
    }

    #[test]
    fn korean_hangul_is_romanized() {
        let line = romanizer().line("사랑해").expect("korean line");
        assert_eq!(line, "saranghae");
    }

    #[test]
    fn cyrillic_and_greek_are_romanized() {
        let r = romanizer();
        assert_eq!(r.line("Привет").as_deref(), Some("Privet"));
        assert_eq!(r.line("Καλημέρα").as_deref(), Some("Kalimera"));
    }
}
