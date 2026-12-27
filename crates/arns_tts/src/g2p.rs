//! French & English Grapheme-to-Phoneme (G2P), Number Expansion, Singing Note Parser & Prosody.

use alloc::string::String;
use alloc::vec::Vec;
use libm::powf;

use crate::phoneme::Phoneme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Auto,
    Fr,
    En,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::Fr => "FR",
            Self::En => "EN",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PhonemeEvent {
    pub phoneme: Phoneme,
    pub dur_ms: f32,
    /// Relative pitch multiplier (1.0 = baseline F0)
    pub pitch_mul: f32,
    /// Optional explicit singing pitch in Hz (0.0 = normal speech prosody)
    pub note_hz: f32,
    /// Accent/stress boost (0.85..1.25)
    pub stress: f32,
}

/// Detect whether text is more likely French or English.
pub fn detect_lang(text: &str) -> Lang {
    let mut fr_score: i32 = 0;
    let mut en_score: i32 = 0;

    for ch in text.chars() {
        match ch {
            'é' | 'è' | 'ê' | 'ë' | 'à' | 'â' | 'ù' | 'û' | 'ô' | 'î' | 'ï' | 'ç' | 'œ' | 'É' | 'È' | 'À' | 'Ç' => {
                fr_score += 5;
            }
            _ => {}
        }
    }

    let lower = to_lower_utf8(text);
    for raw in lower.split(|c: char| !c.is_alphabetic() && c != '\'') {
        if raw.is_empty() {
            continue;
        }
        match raw {
            "le" | "la" | "les" | "un" | "une" | "des" | "du" | "de" | "et" | "est" | "sont"
            | "je" | "tu" | "il" | "elle" | "nous" | "vous" | "ils" | "elles" | "dans" | "avec"
            | "pour" | "sur" | "pas" | "plus" | "bonjour" | "salut" | "merci" | "oui" | "non"
            | "mon" | "ton" | "son" | "ce" | "cette" | "qui" | "que" | "quoi" | "bien" | "tout"
            | "très" | "tres" | "faire" | "être" | "etre" | "avoir" | "mais" | "donc" | "où"
            | "système" | "systeme" | "ordinateur" | "voix" | "musique" | "chante" | "c'est"
            | "j'ai" | "qu'il" | "l'os" => fr_score += 3,

            "the" | "and" | "is" | "are" | "was" | "were" | "you" | "your" | "this" | "that"
            | "with" | "for" | "from" | "have" | "has" | "not" | "but" | "what" | "where"
            | "when" | "how" | "why" | "hello" | "world" | "system" | "kernel" | "operating"
            | "computer" | "voice" | "music" | "welcome" | "bare" | "metal" | "rust" | "speech"
            | "testing" | "one" | "two" | "three" | "all" | "can" | "will" | "just" => en_score += 3,
            _ => {}
        }
        if raw.starts_with("l'") || raw.starts_with("d'") || raw.starts_with("j'") || raw.starts_with("c'") || raw.starts_with("qu'") {
            fr_score += 3;
        }
    }

    if fr_score > en_score {
        Lang::Fr
    } else {
        Lang::En
    }
}

fn to_lower_utf8(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let lc = match c {
            'A'..='Z' => ((c as u8) + 32) as char,
            'À' => 'à', 'Â' => 'â', 'É' => 'é', 'È' => 'è', 'Ê' => 'ê', 'Ë' => 'ë',
            'Î' => 'î', 'Ï' => 'ï', 'Ô' => 'ô', 'Ù' => 'ù', 'Û' => 'û', 'Ç' => 'ç', 'Œ' => 'œ',
            other => other,
        };
        out.push(lc);
    }
    out
}

/// Parse a musical note tag like "C4", "A#3", "Bb4", "C5:2" -> (freq_hz, dur_mult).
fn parse_note_tag(tag: &str) -> Option<(f32, f32)> {
    let (note_part, dur_mult) = if let Some((n, d)) = tag.split_once(':') {
        let m = parse_f32_simple(d).unwrap_or(1.0).clamp(0.25, 6.0);
        (n.trim(), m)
    } else {
        (tag.trim(), 1.0)
    };
    let b = note_part.as_bytes();
    if b.len() < 2 || b.len() > 3 {
        return None;
    }
    let base_semi: i32 = match b[0] {
        b'C' | b'c' => 0,
        b'D' | b'd' => 2,
        b'E' | b'e' => 4,
        b'F' | b'f' => 5,
        b'G' | b'g' => 7,
        b'A' | b'a' => 9,
        b'B' | b'b' => 11,
        _ => return None,
    };
    let (acc, oct_byte) = if b.len() == 3 {
        let a = match b[1] {
            b'#' => 1,
            b'b' | b'B' => -1,
            _ => return None,
        };
        (a, b[2])
    } else {
        (0, b[1])
    };
    if !oct_byte.is_ascii_digit() {
        return None;
    }
    let octave = (oct_byte - b'0') as i32;
    let midi = (octave + 1) * 12 + base_semi + acc;
    let hz = 440.0 * powf(2.0, (midi - 69) as f32 / 12.0);
    Some((hz.clamp(55.0, 1200.0), dur_mult))
}

fn parse_f32_simple(s: &str) -> Option<f32> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut val = 0.0f32;
    let mut frac = 0.0f32;
    let mut div = 1.0f32;
    let mut in_frac = false;
    for b in s.bytes() {
        if b == b'.' && !in_frac {
            in_frac = true;
        } else if b.is_ascii_digit() {
            let d = (b - b'0') as f32;
            if in_frac {
                div *= 10.0;
                frac += d / div;
            } else {
                val = val * 10.0 + d;
            }
        } else {
            return None;
        }
    }
    Some(val + frac)
}

/// Convert input text into timed phoneme events with prosody and optional singing notes.
pub fn text_to_phonemes(text: &str, lang: Lang) -> (Lang, Vec<PhonemeEvent>) {
    let resolved_lang = match lang {
        Lang::Auto => detect_lang(text),
        other => other,
    };

    let mut events = Vec::new();
    let mut current_note_hz = 0.0f32;
    let mut current_dur_mul = 1.0f32;

    // Split into sentences/clauses while preserving punctuation and [Note] tags.
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let mut clause_start_idx = 0usize;

    while i < chars.len() {
        let ch = chars[i];

        // Singing note tag: [C4] or [E4:2] or [off]
        if ch == '[' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == ']') {
                let tag: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                if tag.eq_ignore_ascii_case("off") || tag == "-" {
                    current_note_hz = 0.0;
                    current_dur_mul = 1.0;
                } else if let Some((hz, dm)) = parse_note_tag(&tag) {
                    current_note_hz = hz;
                    current_dur_mul = dm;
                }
                i += rel_end + 2;
                continue;
            }
        }

        // Punctuation -> finalize clause prosody + pause
        if matches!(ch, '.' | '!' | '?' | ',' | ';' | ':' | '\n') {
            apply_clause_prosody(&mut events[clause_start_idx..], ch, current_note_hz > 0.0);
            let pause = match ch {
                ',' | ';' | ':' => Phoneme::ShortPause,
                _ => Phoneme::LongPause,
            };
            events.push(PhonemeEvent {
                phoneme: pause,
                dur_ms: pause.spec().dur_ms,
                pitch_mul: 1.0,
                note_hz: 0.0,
                stress: 1.0,
            });
            clause_start_idx = events.len();
            i += 1;
            continue;
        }

        // Numbers -> expand to spoken words
        if ch.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num_str: String = chars[start..i].iter().collect();
            if let Ok(n) = num_str.parse::<u32>() {
                let words = number_to_words(n, resolved_lang);
                for w in words.split_whitespace() {
                    emit_word(w, resolved_lang, current_note_hz, current_dur_mul, &mut events);
                }
            }
            continue;
        }

        // Alphabetic word (including apostrophes inside words like l'os, don't)
        if ch.is_alphabetic() {
            let start = i;
            while i < chars.len() && (chars[i].is_alphabetic() || chars[i] == '\'' || chars[i] == '’') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let lower = to_lower_utf8(&word);
            emit_word(&lower, resolved_lang, current_note_hz, current_dur_mul, &mut events);
            continue;
        }

        i += 1;
    }

    if clause_start_idx < events.len() {
        apply_clause_prosody(&mut events[clause_start_idx..], '.', current_note_hz > 0.0);
    }

    // Add brief leading & trailing silence for click-free fade
    if !events.is_empty() {
        events.insert(
            0,
            PhonemeEvent {
                phoneme: Phoneme::Sil,
                dur_ms: 35.0,
                pitch_mul: 1.0,
                note_hz: 0.0,
                stress: 1.0,
            },
        );
        events.push(PhonemeEvent {
            phoneme: Phoneme::Sil,
            dur_ms: 80.0,
            pitch_mul: 1.0,
            note_hz: 0.0,
            stress: 1.0,
        });
    }

    (resolved_lang, events)
}

fn apply_clause_prosody(clause: &mut [PhonemeEvent], punct: char, is_singing: bool) {
    if clause.is_empty() || is_singing {
        return;
    }
    let n = clause.len();
    for (idx, ev) in clause.iter_mut().enumerate() {
        if ev.note_hz > 0.0 {
            continue;
        }
        let t = idx as f32 / (n.max(1) as f32);
        // Natural sentence declination: starts slightly higher, tapers gently
        let mut p = 1.07 - 0.16 * t;
        match punct {
            '?' => {
                // Rising intonation on the final 35% of the question
                if t > 0.65 {
                    let u = (t - 0.65) / 0.35;
                    p += 0.32 * u * u;
                }
            }
            '!' => {
                // Energetic higher pitch + slight boost
                p += 0.10 - 0.06 * t;
                ev.stress *= 1.12;
            }
            ',' | ';' | ':' => {
                // Continuation slight rise at end of clause
                if t > 0.80 {
                    p += 0.09 * ((t - 0.80) / 0.20);
                }
            }
            _ => {
                // Declarative gentle final drop
                if t > 0.85 {
                    p -= 0.06 * ((t - 0.85) / 0.15);
                }
            }
        }
        // Subtle pitch prominence on stressed vowels
        if ev.phoneme.spec().is_vowel {
            p *= 1.0 + (ev.stress - 1.0) * 0.25;
        }
        ev.pitch_mul = p.clamp(0.70, 1.55);
    }
}

fn emit_word(
    word: &str,
    lang: Lang,
    note_hz: f32,
    dur_mul: f32,
    out: &mut Vec<PhonemeEvent>,
) {
    let mut phs = Vec::new();
    match lang {
        Lang::Fr | Lang::Auto => g2p_french(word, &mut phs),
        Lang::En => g2p_english(word, &mut phs),
    }

    let vowel_count = phs.iter().filter(|p| p.spec().is_vowel).count();
    let mut vowel_seen = 0usize;

    for (idx, &ph) in phs.iter().enumerate() {
        let sp = ph.spec();
        let mut stress = 1.0f32;
        let mut d = sp.dur_ms;

        if sp.is_vowel {
            vowel_seen += 1;
            // French stresses final syllable; English typically stresses first syllable
            let stressed = match lang {
                Lang::Fr | Lang::Auto => vowel_seen == vowel_count,
                Lang::En => vowel_seen == 1,
            };
            if stressed {
                stress = 1.14;
                d *= 1.12;
            }
            if note_hz > 0.0 {
                // Elongate vowels when singing
                d *= 2.2 * dur_mul;
            }
        } else if note_hz > 0.0 {
            d *= 0.85;
        }

        // Slight lengthening on last phoneme of a word
        if idx + 1 == phs.len() && sp.is_vowel {
            d *= 1.08;
        }

        out.push(PhonemeEvent {
            phoneme: ph,
            dur_ms: d,
            pitch_mul: 1.0,
            note_hz,
            stress,
        });
    }

    // Tiny word boundary gap (coarticulated)
    out.push(PhonemeEvent {
        phoneme: Phoneme::Sil,
        dur_ms: if note_hz > 0.0 { 16.0 } else { 24.0 },
        pitch_mul: 1.0,
        note_hz,
        stress: 1.0,
    });
}

// ================================ FRENCH G2P ================================

fn is_fr_vowel(c: char) -> bool {
    matches!(
        c,
        'a' | 'e' | 'i' | 'o' | 'u' | 'y'
            | 'à' | 'â' | 'é' | 'è' | 'ê' | 'ë' | 'î' | 'ï' | 'ô' | 'ù' | 'û' | 'œ'
    )
}

fn g2p_french(word: &str, out: &mut Vec<Phoneme>) {
    // Handle French elisions like l'os, c'est, j'ai, d'un, qu'il
    if let Some((prefix, rest)) = word.split_once('\'').or_else(|| word.split_once('’')) {
        match prefix {
            "l" => out.push(Phoneme::L),
            "d" => out.push(Phoneme::D),
            "j" => out.push(Phoneme::Zh),
            "c" | "s" => out.push(Phoneme::S),
            "t" => out.push(Phoneme::T),
            "m" => out.push(Phoneme::M),
            "n" => out.push(Phoneme::N),
            "qu" => out.push(Phoneme::K),
            _ => g2p_french(prefix, out),
        }
        if !rest.is_empty() {
            g2p_french(rest, out);
        }
        return;
    }

    // High-frequency French dictionary overrides
    let dict: Option<&[Phoneme]> = match word {
        "arnsos" => Some(&[Phoneme::Aa, Phoneme::Rr, Phoneme::N, Phoneme::S, Phoneme::Oh, Phoneme::Eh, Phoneme::S]),
        "os" => Some(&[Phoneme::Oh, Phoneme::Eh, Phoneme::S]),
        "est" => Some(&[Phoneme::Eh]),
        "et" => Some(&[Phoneme::Ee]),
        "les" => Some(&[Phoneme::L, Phoneme::Ee]),
        "des" => Some(&[Phoneme::D, Phoneme::Ee]),
        "mes" => Some(&[Phoneme::M, Phoneme::Ee]),
        "tes" => Some(&[Phoneme::T, Phoneme::Ee]),
        "ses" => Some(&[Phoneme::S, Phoneme::Ee]),
        "ces" => Some(&[Phoneme::S, Phoneme::Ee]),
        "un" => Some(&[Phoneme::En]),
        "une" => Some(&[Phoneme::Yy, Phoneme::N]),
        "dans" => Some(&[Phoneme::D, Phoneme::An]),
        "sans" => Some(&[Phoneme::S, Phoneme::An]),
        "temps" => Some(&[Phoneme::T, Phoneme::An]),
        "avec" => Some(&[Phoneme::Aa, Phoneme::V, Phoneme::Eh, Phoneme::K]),
        "pour" => Some(&[Phoneme::P, Phoneme::Uw, Phoneme::Rr]),
        "bonjour" => Some(&[Phoneme::B, Phoneme::On, Phoneme::Zh, Phoneme::Uw, Phoneme::Rr]),
        "bonsoir" => Some(&[Phoneme::B, Phoneme::On, Phoneme::S, Phoneme::W, Phoneme::Aa, Phoneme::Rr]),
        "salut" => Some(&[Phoneme::S, Phoneme::Aa, Phoneme::L, Phoneme::Yy]),
        "merci" => Some(&[Phoneme::M, Phoneme::Eh, Phoneme::Rr, Phoneme::S, Phoneme::Iy]),
        "oui" => Some(&[Phoneme::W, Phoneme::Iy]),
        "non" => Some(&[Phoneme::N, Phoneme::On]),
        "bien" => Some(&[Phoneme::B, Phoneme::Y, Phoneme::En]),
        "rien" => Some(&[Phoneme::Rr, Phoneme::Y, Phoneme::En]),
        "vous" => Some(&[Phoneme::V, Phoneme::Uw]),
        "nous" => Some(&[Phoneme::N, Phoneme::Uw]),
        "tout" | "tous" => Some(&[Phoneme::T, Phoneme::Uw]),
        "plus" => Some(&[Phoneme::P, Phoneme::L, Phoneme::Yy]),
        "très" | "tres" => Some(&[Phoneme::T, Phoneme::Rr, Phoneme::Eh]),
        "voix" => Some(&[Phoneme::V, Phoneme::W, Phoneme::Aa]),
        "monsieur" => Some(&[Phoneme::M, Phoneme::Ah, Phoneme::S, Phoneme::Y, Phoneme::Er]),
        "femme" => Some(&[Phoneme::F, Phoneme::Aa, Phoneme::M]),
        "rust" => Some(&[Phoneme::Rr, Phoneme::Ah, Phoneme::S, Phoneme::T]),
        "cpu" => Some(&[Phoneme::S, Phoneme::Ee, Phoneme::P, Phoneme::Ee, Phoneme::Yy]),
        "ai" | "ia" => Some(&[Phoneme::Iy, Phoneme::Aa]),
        "tts" => Some(&[Phoneme::T, Phoneme::Ee, Phoneme::T, Phoneme::Ee, Phoneme::Eh, Phoneme::S]),
        _ => None,
    };
    if let Some(d) = dict {
        out.extend_from_slice(d);
        return;
    }

    let c: Vec<char> = word.chars().collect();
    let n = c.len();
    let mut i = 0usize;

    while i < n {
        let ch = c[i];
        let next = c.get(i + 1).copied().unwrap_or('\0');
        let next2 = c.get(i + 2).copied().unwrap_or('\0');
        let next3 = c.get(i + 3).copied().unwrap_or('\0');
        let prev = if i > 0 { c[i - 1] } else { '\0' };

        // Collapse double identical consonants (e.g. "tt", "ll", "ss")
        if ch == next && !is_fr_vowel(ch) && ch != 'c' {
            if ch == 's' {
                out.push(Phoneme::S);
                i += 2;
                continue;
            }
            if ch == 'l' && prev == 'i' {
                out.push(Phoneme::Y);
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }

        // Trigraphs
        if ch == 'e' && next == 'a' && next2 == 'u' {
            out.push(Phoneme::Oh);
            i += 3;
            continue;
        }
        if ch == 'o' && next == 'e' && next2 == 'u' {
            out.push(Phoneme::Er);
            i += 3;
            continue;
        }
        if (ch == 'a' || ch == 'e') && next == 'i' && (next2 == 'n' || next2 == 'm') && !is_fr_vowel(next3) {
            out.push(Phoneme::En);
            i += 3;
            continue;
        }
        if ch == 't' && next == 'i' && next2 == 'o' && next3 == 'n' {
            out.push(Phoneme::S);
            out.push(Phoneme::Y);
            out.push(Phoneme::On);
            i += 4;
            continue;
        }

        // Digraphs
        match (ch, next) {
            ('o', 'u') | ('o', 'ù') | ('o', 'û') => { out.push(Phoneme::Uw); i += 2; continue; }
            ('o', 'i') => { out.push(Phoneme::W); out.push(Phoneme::Aa); i += 2; continue; }
            ('a', 'u') => { out.push(Phoneme::Oh); i += 2; continue; }
            ('e', 'u') | ('œ', 'u') => { out.push(Phoneme::Er); i += 2; continue; }
            ('a', 'i') | ('e', 'i') => { out.push(Phoneme::Eh); i += 2; continue; }
            ('c', 'h') => { out.push(Phoneme::Sh); i += 2; continue; }
            ('p', 'h') => { out.push(Phoneme::F); i += 2; continue; }
            ('g', 'n') => { out.push(Phoneme::N); out.push(Phoneme::Y); i += 2; continue; }
            ('q', 'u') => { out.push(Phoneme::K); i += 2; continue; }
            ('g', 'u') if matches!(next2, 'e' | 'i' | 'y' | 'é' | 'è') => { out.push(Phoneme::G); i += 2; continue; }
            ('e', 'r') | ('e', 'z') if i + 2 == n && n > 2 => { out.push(Phoneme::Ee); i += 2; continue; }
            ('e', 't') if i + 2 == n => { out.push(Phoneme::Eh); i += 2; continue; }
            _ => {}
        }

        // French nasal vowels (when followed by consonant or word end, and not double n/m)
        if matches!(next, 'n' | 'm') && !is_fr_vowel(next2) && next2 != next {
            match ch {
                'a' | 'e' => { out.push(Phoneme::An); i += 2; continue; }
                'i' | 'y' | 'u' => { out.push(Phoneme::En); i += 2; continue; }
                'o' => { out.push(Phoneme::On); i += 2; continue; }
                _ => {}
            }
        }

        // Final silent letters in French
        if i + 1 == n {
            match ch {
                'e' if n > 2 => { i += 1; continue; }
                's' | 't' | 'd' | 'p' | 'x' | 'z' if n > 2 => { i += 1; continue; }
                _ => {}
            }
        }
        // Silent "-ent" verb ending on longer words
        if ch == 'e' && next == 'n' && next2 == 't' && i + 3 == n && n >= 5 {
            i += 3;
            continue;
        }

        // Single characters
        match ch {
            'a' | 'à' | 'â' => out.push(Phoneme::Aa),
            'é' => out.push(Phoneme::Ee),
            'è' | 'ê' | 'ë' => out.push(Phoneme::Eh),
            'e' => {
                if !is_fr_vowel(next) && !is_fr_vowel(next2) && next != '\0' && next2 != '\0' {
                    out.push(Phoneme::Eh);
                } else {
                    out.push(Phoneme::Ah);
                }
            }
            'i' | 'î' | 'ï' => {
                if is_fr_vowel(next) && next != 'e' {
                    out.push(Phoneme::Y);
                } else {
                    out.push(Phoneme::Iy);
                }
            }
            'y' => {
                if is_fr_vowel(next) { out.push(Phoneme::Y); } else { out.push(Phoneme::Iy); }
            }
            'o' | 'ô' => out.push(if ch == 'ô' { Phoneme::Oh } else { Phoneme::Ao }),
            'u' | 'ù' | 'û' => out.push(Phoneme::Yy),
            'œ' => out.push(Phoneme::Er),
            'b' => out.push(Phoneme::B),
            'c' => {
                if matches!(next, 'e' | 'i' | 'y' | 'é' | 'è' | 'ê') {
                    out.push(Phoneme::S);
                } else {
                    out.push(Phoneme::K);
                }
            }
            'ç' => out.push(Phoneme::S),
            'd' => out.push(Phoneme::D),
            'f' => out.push(Phoneme::F),
            'g' => {
                if matches!(next, 'e' | 'i' | 'y' | 'é' | 'è' | 'ê') {
                    out.push(Phoneme::Zh);
                } else {
                    out.push(Phoneme::G);
                }
            }
            'h' => {} // French 'h' is silent
            'j' => out.push(Phoneme::Zh),
            'k' | 'q' => out.push(Phoneme::K),
            'l' => out.push(Phoneme::L),
            'm' => out.push(Phoneme::M),
            'n' => out.push(Phoneme::N),
            'p' => out.push(Phoneme::P),
            'r' => out.push(Phoneme::Rr),
            's' => {
                if is_fr_vowel(prev) && is_fr_vowel(next) {
                    out.push(Phoneme::Z);
                } else {
                    out.push(Phoneme::S);
                }
            }
            't' => out.push(Phoneme::T),
            'v' => out.push(Phoneme::V),
            'w' => out.push(Phoneme::W),
            'x' => { out.push(Phoneme::K); out.push(Phoneme::S); }
            'z' => out.push(Phoneme::Z),
            _ => {}
        }
        i += 1;
    }
}

// ================================ ENGLISH G2P ================================

fn is_en_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')
}

fn g2p_english(word: &str, out: &mut Vec<Phoneme>) {
    let dict: Option<&[Phoneme]> = match word {
        "arnsos" => Some(&[Phoneme::Aa, Phoneme::R, Phoneme::N, Phoneme::Z, Phoneme::Ow, Phoneme::Eh, Phoneme::S]),
        "the" => Some(&[Phoneme::Dh, Phoneme::Ah]),
        "a" => Some(&[Phoneme::Ah]),
        "i" => Some(&[Phoneme::Ay]),
        "you" => Some(&[Phoneme::Y, Phoneme::Uw]),
        "your" => Some(&[Phoneme::Y, Phoneme::Ao, Phoneme::R]),
        "are" => Some(&[Phoneme::Aa, Phoneme::R]),
        "is" => Some(&[Phoneme::Ih, Phoneme::Z]),
        "was" => Some(&[Phoneme::W, Phoneme::Ah, Phoneme::Z]),
        "were" => Some(&[Phoneme::W, Phoneme::Er]),
        "have" => Some(&[Phoneme::H, Phoneme::Ae, Phoneme::V]),
        "has" => Some(&[Phoneme::H, Phoneme::Ae, Phoneme::Z]),
        "this" => Some(&[Phoneme::Dh, Phoneme::Ih, Phoneme::S]),
        "that" => Some(&[Phoneme::Dh, Phoneme::Ae, Phoneme::T]),
        "with" => Some(&[Phoneme::W, Phoneme::Ih, Phoneme::Dh]),
        "what" => Some(&[Phoneme::W, Phoneme::Ah, Phoneme::T]),
        "where" => Some(&[Phoneme::W, Phoneme::Eh, Phoneme::R]),
        "when" => Some(&[Phoneme::W, Phoneme::Eh, Phoneme::N]),
        "who" => Some(&[Phoneme::H, Phoneme::Uw]),
        "how" => Some(&[Phoneme::H, Phoneme::Aw]),
        "why" => Some(&[Phoneme::W, Phoneme::Ay]),
        "hello" => Some(&[Phoneme::H, Phoneme::Ah, Phoneme::L, Phoneme::Ow]),
        "world" => Some(&[Phoneme::W, Phoneme::Er, Phoneme::L, Phoneme::D]),
        "welcome" => Some(&[Phoneme::W, Phoneme::Eh, Phoneme::L, Phoneme::K, Phoneme::Ah, Phoneme::M]),
        "to" => Some(&[Phoneme::T, Phoneme::Uw]),
        "of" => Some(&[Phoneme::Ah, Phoneme::V]),
        "for" => Some(&[Phoneme::F, Phoneme::Ao, Phoneme::R]),
        "from" => Some(&[Phoneme::F, Phoneme::R, Phoneme::Ah, Phoneme::M]),
        "system" => Some(&[Phoneme::S, Phoneme::Ih, Phoneme::S, Phoneme::T, Phoneme::Ah, Phoneme::M]),
        "kernel" => Some(&[Phoneme::K, Phoneme::Er, Phoneme::N, Phoneme::Ah, Phoneme::L]),
        "operating" => Some(&[Phoneme::Aa, Phoneme::P, Phoneme::Er, Phoneme::Ey, Phoneme::T, Phoneme::Ih, Phoneme::Ng]),
        "computer" => Some(&[Phoneme::K, Phoneme::Ah, Phoneme::M, Phoneme::P, Phoneme::Y, Phoneme::Uw, Phoneme::T, Phoneme::Er]),
        "voice" => Some(&[Phoneme::V, Phoneme::Oy, Phoneme::S]),
        "speech" => Some(&[Phoneme::S, Phoneme::P, Phoneme::Iy, Phoneme::Ch]),
        "music" => Some(&[Phoneme::M, Phoneme::Y, Phoneme::Uw, Phoneme::Z, Phoneme::Ih, Phoneme::K]),
        "rust" => Some(&[Phoneme::R, Phoneme::Ah, Phoneme::S, Phoneme::T]),
        "bare" => Some(&[Phoneme::B, Phoneme::Eh, Phoneme::R]),
        "metal" => Some(&[Phoneme::M, Phoneme::Eh, Phoneme::T, Phoneme::Ah, Phoneme::L]),
        "one" => Some(&[Phoneme::W, Phoneme::Ah, Phoneme::N]),
        "two" => Some(&[Phoneme::T, Phoneme::Uw]),
        "three" => Some(&[Phoneme::Th, Phoneme::R, Phoneme::Iy]),
        "four" => Some(&[Phoneme::F, Phoneme::Ao, Phoneme::R]),
        "five" => Some(&[Phoneme::F, Phoneme::Ay, Phoneme::V]),
        "six" => Some(&[Phoneme::S, Phoneme::Ih, Phoneme::K, Phoneme::S]),
        "seven" => Some(&[Phoneme::S, Phoneme::Eh, Phoneme::V, Phoneme::Ah, Phoneme::N]),
        "eight" => Some(&[Phoneme::Ey, Phoneme::T]),
        "nine" => Some(&[Phoneme::N, Phoneme::Ay, Phoneme::N]),
        "ten" => Some(&[Phoneme::T, Phoneme::Eh, Phoneme::N]),
        "zero" => Some(&[Phoneme::Z, Phoneme::Iy, Phoneme::R, Phoneme::Ow]),
        "online" => Some(&[Phoneme::Ao, Phoneme::N, Phoneme::L, Phoneme::Ay, Phoneme::N]),
        "ready" => Some(&[Phoneme::R, Phoneme::Eh, Phoneme::D, Phoneme::Iy]),
        "all" => Some(&[Phoneme::Ao, Phoneme::L]),
        "now" => Some(&[Phoneme::N, Phoneme::Aw]),
        "new" => Some(&[Phoneme::N, Phoneme::Y, Phoneme::Uw]),
        "good" => Some(&[Phoneme::G, Phoneme::Uh, Phoneme::D]),
        "time" => Some(&[Phoneme::T, Phoneme::Ay, Phoneme::M]),
        "science" => Some(&[Phoneme::S, Phoneme::Ay, Phoneme::Ah, Phoneme::N, Phoneme::S]),
        "cake" => Some(&[Phoneme::K, Phoneme::Ey, Phoneme::K]),
        "lie" => Some(&[Phoneme::L, Phoneme::Ay]),
        "alive" => Some(&[Phoneme::Ah, Phoneme::L, Phoneme::Ay, Phoneme::V]),
        "still" => Some(&[Phoneme::S, Phoneme::T, Phoneme::Ih, Phoneme::L]),
        "ai" => Some(&[Phoneme::Ey, Phoneme::Ay]),
        "os" => Some(&[Phoneme::Ow, Phoneme::Eh, Phoneme::S]),
        "cpu" => Some(&[Phoneme::S, Phoneme::Iy, Phoneme::P, Phoneme::Iy, Phoneme::Y, Phoneme::Uw]),
        "tts" => Some(&[Phoneme::T, Phoneme::Iy, Phoneme::T, Phoneme::Iy, Phoneme::Eh, Phoneme::S]),
        _ => None,
    };
    if let Some(d) = dict {
        out.extend_from_slice(d);
        return;
    }

    let c: Vec<char> = word.chars().filter(|ch| ch.is_alphabetic()).collect();
    let n = c.len();
    let mut i = 0usize;

    let has_silent_e = n >= 3 && c[n - 1] == 'e' && !is_en_vowel(c[n - 2]);

    while i < n {
        let ch = c[i];
        let next = c.get(i + 1).copied().unwrap_or('\0');
        let next2 = c.get(i + 2).copied().unwrap_or('\0');
        let next3 = c.get(i + 3).copied().unwrap_or('\0');

        // Collapse double consonants
        if ch == next && !is_en_vowel(ch) {
            i += 1;
            continue;
        }

        // Common suffixes / trigraphs
        if ch == 't' && next == 'i' && next2 == 'o' && next3 == 'n' {
            out.push(Phoneme::Sh);
            out.push(Phoneme::Ah);
            out.push(Phoneme::N);
            i += 4;
            continue;
        }
        if ch == 'i' && next == 'g' && next2 == 'h' {
            out.push(Phoneme::Ay);
            i += 3;
            continue;
        }
        if ch == 'i' && next == 'n' && next2 == 'g' && i + 3 == n {
            out.push(Phoneme::Ih);
            out.push(Phoneme::Ng);
            i += 3;
            continue;
        }

        // Digraphs
        match (ch, next) {
            ('c', 'h') => { out.push(Phoneme::Ch); i += 2; continue; }
            ('s', 'h') => { out.push(Phoneme::Sh); i += 2; continue; }
            ('t', 'h') => { out.push(Phoneme::Th); i += 2; continue; }
            ('p', 'h') => { out.push(Phoneme::F); i += 2; continue; }
            ('w', 'h') => { out.push(Phoneme::W); i += 2; continue; }
            ('c', 'k') => { out.push(Phoneme::K); i += 2; continue; }
            ('n', 'g') => { out.push(Phoneme::Ng); i += 2; continue; }
            ('q', 'u') => { out.push(Phoneme::K); out.push(Phoneme::W); i += 2; continue; }
            ('e', 'e') | ('e', 'a') => { out.push(Phoneme::Iy); i += 2; continue; }
            ('o', 'o') => { out.push(Phoneme::Uw); i += 2; continue; }
            ('o', 'u') => { out.push(Phoneme::Aw); i += 2; continue; }
            ('o', 'w') => { out.push(Phoneme::Ow); i += 2; continue; }
            ('a', 'i') | ('a', 'y') => { out.push(Phoneme::Ey); i += 2; continue; }
            ('o', 'i') | ('o', 'y') => { out.push(Phoneme::Oy); i += 2; continue; }
            ('a', 'w') | ('a', 'u') => { out.push(Phoneme::Ao); i += 2; continue; }
            ('a', 'r') => { out.push(Phoneme::Aa); out.push(Phoneme::R); i += 2; continue; }
            ('e', 'r') | ('i', 'r') | ('u', 'r') => { out.push(Phoneme::Er); i += 2; continue; }
            ('o', 'r') => { out.push(Phoneme::Ao); out.push(Phoneme::R); i += 2; continue; }
            _ => {}
        }

        // Silent final 'e'
        if ch == 'e' && i + 1 == n && has_silent_e {
            i += 1;
            continue;
        }

        let long_by_e = has_silent_e && i + 3 == n;

        match ch {
            'a' => out.push(if long_by_e { Phoneme::Ey } else { Phoneme::Ae }),
            'e' => out.push(if long_by_e { Phoneme::Iy } else { Phoneme::Eh }),
            'i' => out.push(if long_by_e { Phoneme::Ay } else { Phoneme::Ih }),
            'o' => out.push(if long_by_e { Phoneme::Ow } else { Phoneme::Ao }),
            'u' => out.push(if long_by_e { Phoneme::Uw } else { Phoneme::Ah }),
            'y' => {
                if i == 0 { out.push(Phoneme::Y); }
                else if i + 1 == n && n > 3 { out.push(Phoneme::Iy); }
                else { out.push(Phoneme::Ay); }
            }
            'b' => out.push(Phoneme::B),
            'c' => out.push(if matches!(next, 'e' | 'i' | 'y') { Phoneme::S } else { Phoneme::K }),
            'd' => out.push(Phoneme::D),
            'f' => out.push(Phoneme::F),
            'g' => out.push(if matches!(next, 'e' | 'i' | 'y') { Phoneme::Jh } else { Phoneme::G }),
            'h' => out.push(Phoneme::H),
            'j' => out.push(Phoneme::Jh),
            'k' | 'q' => out.push(Phoneme::K),
            'l' => out.push(Phoneme::L),
            'm' => out.push(Phoneme::M),
            'n' => out.push(Phoneme::N),
            'p' => out.push(Phoneme::P),
            'r' => out.push(Phoneme::R),
            's' => out.push(Phoneme::S),
            't' => out.push(Phoneme::T),
            'v' => out.push(Phoneme::V),
            'w' => out.push(Phoneme::W),
            'x' => { out.push(Phoneme::K); out.push(Phoneme::S); }
            'z' => out.push(Phoneme::Z),
            _ => {}
        }
        i += 1;
    }
}

// ================================ NUMBER EXPANSION ================================

fn number_to_words(n: u32, lang: Lang) -> String {
    match lang {
        Lang::En => number_en(n),
        Lang::Fr | Lang::Auto => number_fr(n),
    }
}

fn number_en(n: u32) -> String {
    const ONES: [&str; 20] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
        "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen",
        "eighteen", "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    if n < 20 {
        return String::from(ONES[n as usize]);
    }
    if n < 100 {
        let mut s = String::from(TENS[(n / 10) as usize]);
        if n % 10 != 0 {
            s.push(' ');
            s.push_str(ONES[(n % 10) as usize]);
        }
        return s;
    }
    if n < 1000 {
        let mut s = String::from(ONES[(n / 100) as usize]);
        s.push_str(" hundred");
        if n % 100 != 0 {
            s.push(' ');
            s.push_str(&number_en(n % 100));
        }
        return s;
    }
    if n < 1_000_000 {
        let mut s = number_en(n / 1000);
        s.push_str(" thousand");
        if n % 1000 != 0 {
            s.push(' ');
            s.push_str(&number_en(n % 1000));
        }
        return s;
    }
    String::from("million")
}

fn number_fr(n: u32) -> String {
    const ONES: [&str; 17] = [
        "zéro", "un", "deux", "trois", "quatre", "cinq", "six", "sept", "huit", "neuf",
        "dix", "onze", "douze", "treize", "quatorze", "quinze", "seize",
    ];
    if n <= 16 {
        return String::from(ONES[n as usize]);
    }
    if n < 20 {
        let mut s = String::from("dix ");
        s.push_str(ONES[(n - 10) as usize]);
        return s;
    }
    if n < 70 {
        const TENS: [&str; 7] = ["", "", "vingt", "trente", "quarante", "cinquante", "soixante"];
        let mut s = String::from(TENS[(n / 10) as usize]);
        let r = n % 10;
        if r == 1 {
            s.push_str(" et un");
        } else if r > 1 {
            s.push(' ');
            s.push_str(ONES[r as usize]);
        }
        return s;
    }
    if n < 80 {
        let mut s = String::from("soixante ");
        s.push_str(&number_fr(n - 60));
        return s;
    }
    if n < 100 {
        let mut s = String::from("quatre vingt");
        if n > 80 {
            s.push(' ');
            s.push_str(&number_fr(n - 80));
        }
        return s;
    }
    if n < 1000 {
        let h = n / 100;
        let mut s = if h == 1 {
            String::from("cent")
        } else {
            let mut t = String::from(ONES[h as usize]);
            t.push_str(" cent");
            t
        };
        if n % 100 != 0 {
            s.push(' ');
            s.push_str(&number_fr(n % 100));
        }
        return s;
    }
    if n < 1_000_000 {
        let th = n / 1000;
        let mut s = if th == 1 {
            String::from("mille")
        } else {
            let mut t = number_fr(th);
            t.push_str(" mille");
            t
        };
        if n % 1000 != 0 {
            s.push(' ');
            s.push_str(&number_fr(n % 1000));
        }
        return s;
    }
    String::from("million")
}
