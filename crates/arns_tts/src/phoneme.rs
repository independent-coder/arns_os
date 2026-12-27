//! Phoneme inventory and Klatt-80 acoustic formant targets (French & English).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phoneme {
    // Vowels
    Aa, // "a" (patte / father)
    Ae, // "æ" (cat)
    Ah, // "ə / ʌ" (le / but)
    Ao, // "ɔ" (porte / thought)
    Eh, // "ɛ" (mère / bed)
    Ee, // "e" (été / café)
    Er, // "ø / ɜ" (peu / bird)
    Ih, // "ɪ" (bit)
    Iy, // "i" (vie / see)
    Oh, // "o" (beau / go)
    Uh, // "ʊ" (book)
    Uw, // "u" (vous / blue)
    Yy, // "y" (tu / lune - French rounded front vowel)

    // French Nasal Vowels
    An, // "ɑ̃" (dans / vent)
    En, // "ɛ̃" (vin / matin)
    On, // "ɔ̃" (bon / monde)

    // English Diphthongs
    Ay, // "aɪ" (my)
    Aw, // "aʊ" (now)
    Oy, // "ɔɪ" (boy)
    Ey, // "eɪ" (day)
    Ow, // "oʊ" (show)

    // Approximants & Liquids
    W,
    Y,
    L,
    R,  // English retroflex / approximant
    Rr, // French uvular / soft r

    // Nasals
    M,
    N,
    Ng,

    // Fricatives
    F,
    V,
    Th, // voiceless "think"
    Dh, // voiced "this"
    S,
    Z,
    Sh, // "ch" / "sh"
    Zh, // "j" / "ge"
    H,

    // Plosives
    P,
    B,
    T,
    D,
    K,
    G,

    // Affricates
    Ch,
    Jh,

    // Pauses
    Sil,
    ShortPause,
    LongPause,
}

#[derive(Clone, Copy, Debug)]
pub struct PhonemeSpec {
    pub f1: f32,
    pub f2: f32,
    pub f3: f32,
    pub f4: f32,
    pub b1: f32,
    pub b2: f32,
    pub b3: f32,
    /// Optional diphthong end targets (0.0 = monophthong)
    pub f1_end: f32,
    pub f2_end: f32,
    pub f3_end: f32,
    /// Voicing amplitude (0.0..1.0)
    pub av: f32,
    /// Aspiration noise amplitude (0.0..1.0)
    pub ah: f32,
    /// Frication noise amplitude (0.0..1.0)
    pub af: f32,
    /// Parallel frication center frequency & bandwidth
    pub f_fric: f32,
    pub b_fric: f32,
    /// Nasal coupling (0.0..1.0)
    pub nasal: f32,
    /// Default duration in milliseconds
    pub dur_ms: f32,
    /// True for plosives (brief closure then burst)
    pub is_plosive: bool,
    /// True for vowels (carry pitch / singing notes)
    pub is_vowel: bool,
}

impl Phoneme {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Aa => "a",
            Self::Ae => "ae",
            Self::Ah => "ah",
            Self::Ao => "ao",
            Self::Eh => "eh",
            Self::Ee => "ee",
            Self::Er => "eu",
            Self::Ih => "ih",
            Self::Iy => "i",
            Self::Oh => "o",
            Self::Uh => "uh",
            Self::Uw => "u",
            Self::Yy => "y",
            Self::An => "an",
            Self::En => "in",
            Self::On => "on",
            Self::Ay => "ay",
            Self::Aw => "aw",
            Self::Oy => "oy",
            Self::Ey => "ey",
            Self::Ow => "ow",
            Self::W => "w",
            Self::Y => "j",
            Self::L => "l",
            Self::R => "r",
            Self::Rr => "R",
            Self::M => "m",
            Self::N => "n",
            Self::Ng => "ng",
            Self::F => "f",
            Self::V => "v",
            Self::Th => "th",
            Self::Dh => "dh",
            Self::S => "s",
            Self::Z => "z",
            Self::Sh => "sh",
            Self::Zh => "zh",
            Self::H => "h",
            Self::P => "p",
            Self::B => "b",
            Self::T => "t",
            Self::D => "d",
            Self::K => "k",
            Self::G => "g",
            Self::Ch => "ch",
            Self::Jh => "jh",
            Self::Sil => "_",
            Self::ShortPause => ",",
            Self::LongPause => ".",
        }
    }

    pub fn spec(self) -> PhonemeSpec {
        // Helper constructors for readability
        const fn vowel(f1: f32, f2: f32, f3: f32, dur_ms: f32) -> PhonemeSpec {
            PhonemeSpec {
                f1, f2, f3, f4: 3500.0,
                b1: 65.0, b2: 100.0, b3: 150.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 1.0, ah: 0.04, af: 0.0,
                f_fric: 3500.0, b_fric: 600.0,
                nasal: 0.0, dur_ms,
                is_plosive: false, is_vowel: true,
            }
        }
        const fn nasal_vowel(f1: f32, f2: f32, f3: f32, dur_ms: f32) -> PhonemeSpec {
            PhonemeSpec {
                f1, f2, f3, f4: 3450.0,
                b1: 95.0, b2: 130.0, b3: 180.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.96, ah: 0.04, af: 0.0,
                f_fric: 3200.0, b_fric: 600.0,
                nasal: 0.55, dur_ms,
                is_plosive: false, is_vowel: true,
            }
        }
        const fn diph(f1: f32, f2: f32, f3: f32, f1e: f32, f2e: f32, f3e: f32, dur_ms: f32) -> PhonemeSpec {
            PhonemeSpec {
                f1, f2, f3, f4: 3500.0,
                b1: 65.0, b2: 105.0, b3: 150.0,
                f1_end: f1e, f2_end: f2e, f3_end: f3e,
                av: 1.0, ah: 0.04, af: 0.0,
                f_fric: 3500.0, b_fric: 600.0,
                nasal: 0.0, dur_ms,
                is_plosive: false, is_vowel: true,
            }
        }

        match self {
            // Vowels (male reference frequencies; scaled by VoicePreset)
            Self::Aa => vowel(730.0, 1220.0, 2500.0, 105.0),
            Self::Ae => vowel(660.0, 1720.0, 2410.0, 105.0),
            Self::Ah => vowel(540.0, 1320.0, 2480.0, 72.0),
            Self::Ao => vowel(570.0, 880.0, 2410.0, 105.0),
            Self::Eh => vowel(550.0, 1840.0, 2520.0, 95.0),
            Self::Ee => vowel(390.0, 2120.0, 2720.0, 95.0),
            Self::Er => vowel(460.0, 1450.0, 2250.0, 100.0),
            Self::Ih => vowel(410.0, 1950.0, 2560.0, 78.0),
            Self::Iy => vowel(285.0, 2280.0, 3020.0, 95.0),
            Self::Oh => vowel(430.0, 820.0, 2450.0, 105.0),
            Self::Uh => vowel(440.0, 1020.0, 2280.0, 80.0),
            Self::Uw => vowel(305.0, 820.0, 2260.0, 100.0),
            Self::Yy => vowel(290.0, 1850.0, 2250.0, 95.0),

            // French nasal vowels
            Self::An => nasal_vowel(650.0, 1120.0, 2450.0, 115.0),
            Self::En => nasal_vowel(530.0, 1680.0, 2500.0, 110.0),
            Self::On => nasal_vowel(450.0, 850.0, 2400.0, 115.0),

            // Diphthongs
            Self::Ay => diph(720.0, 1250.0, 2500.0, 340.0, 2180.0, 2850.0, 145.0),
            Self::Aw => diph(710.0, 1200.0, 2480.0, 360.0, 850.0, 2300.0, 145.0),
            Self::Oy => diph(540.0, 880.0, 2420.0, 330.0, 2180.0, 2800.0, 150.0),
            Self::Ey => diph(490.0, 1900.0, 2560.0, 310.0, 2240.0, 2900.0, 130.0),
            Self::Ow => diph(480.0, 920.0, 2420.0, 330.0, 780.0, 2280.0, 135.0),

            // Approximants & Liquids
            Self::W => PhonemeSpec {
                f1: 310.0, f2: 720.0, f3: 2220.0, f4: 3400.0,
                b1: 70.0, b2: 90.0, b3: 150.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.85, ah: 0.03, af: 0.0, f_fric: 2500.0, b_fric: 500.0,
                nasal: 0.0, dur_ms: 68.0, is_plosive: false, is_vowel: false,
            },
            Self::Y => PhonemeSpec {
                f1: 280.0, f2: 2250.0, f3: 3000.0, f4: 3600.0,
                b1: 65.0, b2: 100.0, b3: 160.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.85, ah: 0.03, af: 0.0, f_fric: 3200.0, b_fric: 500.0,
                nasal: 0.0, dur_ms: 62.0, is_plosive: false, is_vowel: false,
            },
            Self::L => PhonemeSpec {
                f1: 360.0, f2: 1120.0, f3: 2680.0, f4: 3500.0,
                b1: 80.0, b2: 120.0, b3: 180.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.85, ah: 0.02, af: 0.0, f_fric: 3000.0, b_fric: 600.0,
                nasal: 0.0, dur_ms: 72.0, is_plosive: false, is_vowel: false,
            },
            Self::R => PhonemeSpec {
                f1: 420.0, f2: 1250.0, f3: 1680.0, f4: 3300.0,
                b1: 85.0, b2: 110.0, b3: 150.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.82, ah: 0.03, af: 0.0, f_fric: 2400.0, b_fric: 600.0,
                nasal: 0.0, dur_ms: 72.0, is_plosive: false, is_vowel: false,
            },
            Self::Rr => PhonemeSpec {
                f1: 480.0, f2: 1180.0, f3: 2250.0, f4: 3350.0,
                b1: 110.0, b2: 150.0, b3: 220.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.72, ah: 0.14, af: 0.18, f_fric: 1650.0, b_fric: 500.0,
                nasal: 0.0, dur_ms: 68.0, is_plosive: false, is_vowel: false,
            },

            // Nasals
            Self::M => PhonemeSpec {
                f1: 270.0, f2: 1050.0, f3: 2200.0, f4: 3300.0,
                b1: 90.0, b2: 160.0, b3: 220.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.76, ah: 0.01, af: 0.0, f_fric: 2200.0, b_fric: 500.0,
                nasal: 0.90, dur_ms: 75.0, is_plosive: false, is_vowel: false,
            },
            Self::N => PhonemeSpec {
                f1: 280.0, f2: 1550.0, f3: 2550.0, f4: 3400.0,
                b1: 90.0, b2: 170.0, b3: 220.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.76, ah: 0.01, af: 0.0, f_fric: 2600.0, b_fric: 500.0,
                nasal: 0.90, dur_ms: 70.0, is_plosive: false, is_vowel: false,
            },
            Self::Ng => PhonemeSpec {
                f1: 290.0, f2: 1850.0, f3: 2450.0, f4: 3350.0,
                b1: 100.0, b2: 180.0, b3: 230.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.74, ah: 0.01, af: 0.0, f_fric: 2600.0, b_fric: 500.0,
                nasal: 0.92, dur_ms: 78.0, is_plosive: false, is_vowel: false,
            },

            // Fricatives
            Self::F => PhonemeSpec {
                f1: 350.0, f2: 1300.0, f3: 2450.0, f4: 3500.0,
                b1: 150.0, b2: 200.0, b3: 280.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.12, af: 0.55, f_fric: 4800.0, b_fric: 1600.0,
                nasal: 0.0, dur_ms: 85.0, is_plosive: false, is_vowel: false,
            },
            Self::V => PhonemeSpec {
                f1: 340.0, f2: 1280.0, f3: 2420.0, f4: 3450.0,
                b1: 130.0, b2: 180.0, b3: 250.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.58, ah: 0.06, af: 0.34, f_fric: 4400.0, b_fric: 1400.0,
                nasal: 0.0, dur_ms: 72.0, is_plosive: false, is_vowel: false,
            },
            Self::Th => PhonemeSpec {
                f1: 380.0, f2: 1550.0, f3: 2550.0, f4: 3500.0,
                b1: 150.0, b2: 200.0, b3: 280.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.14, af: 0.45, f_fric: 5200.0, b_fric: 1800.0,
                nasal: 0.0, dur_ms: 80.0, is_plosive: false, is_vowel: false,
            },
            Self::Dh => PhonemeSpec {
                f1: 360.0, f2: 1550.0, f3: 2550.0, f4: 3500.0,
                b1: 130.0, b2: 180.0, b3: 250.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.60, ah: 0.06, af: 0.28, f_fric: 4800.0, b_fric: 1500.0,
                nasal: 0.0, dur_ms: 62.0, is_plosive: false, is_vowel: false,
            },
            Self::S => PhonemeSpec {
                f1: 350.0, f2: 1700.0, f3: 2700.0, f4: 3700.0,
                b1: 150.0, b2: 200.0, b3: 260.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.05, af: 0.55, f_fric: 5000.0, b_fric: 1500.0,
                nasal: 0.0, dur_ms: 82.0, is_plosive: false, is_vowel: false,
            },
            Self::Z => PhonemeSpec {
                f1: 330.0, f2: 1680.0, f3: 2680.0, f4: 3650.0,
                b1: 120.0, b2: 180.0, b3: 240.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.62, ah: 0.04, af: 0.32, f_fric: 4800.0, b_fric: 1400.0,
                nasal: 0.0, dur_ms: 72.0, is_plosive: false, is_vowel: false,
            },
            Self::Sh => PhonemeSpec {
                f1: 380.0, f2: 1950.0, f3: 2650.0, f4: 3550.0,
                b1: 140.0, b2: 190.0, b3: 250.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.06, af: 0.52, f_fric: 2700.0, b_fric: 1000.0,
                nasal: 0.0, dur_ms: 82.0, is_plosive: false, is_vowel: false,
            },
            Self::Zh => PhonemeSpec {
                f1: 360.0, f2: 1920.0, f3: 2620.0, f4: 3500.0,
                b1: 120.0, b2: 170.0, b3: 230.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.64, ah: 0.04, af: 0.30, f_fric: 2600.0, b_fric: 950.0,
                nasal: 0.0, dur_ms: 72.0, is_plosive: false, is_vowel: false,
            },
            Self::H => PhonemeSpec {
                f1: 500.0, f2: 1450.0, f3: 2500.0, f4: 3500.0,
                b1: 140.0, b2: 200.0, b3: 280.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.58, af: 0.10, f_fric: 2400.0, b_fric: 1200.0,
                nasal: 0.0, dur_ms: 62.0, is_plosive: false, is_vowel: false,
            },

            // Plosives
            Self::P => PhonemeSpec {
                f1: 300.0, f2: 1050.0, f3: 2250.0, f4: 3350.0,
                b1: 120.0, b2: 180.0, b3: 240.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.35, af: 0.58, f_fric: 1800.0, b_fric: 900.0,
                nasal: 0.0, dur_ms: 78.0, is_plosive: true, is_vowel: false,
            },
            Self::B => PhonemeSpec {
                f1: 280.0, f2: 1050.0, f3: 2250.0, f4: 3350.0,
                b1: 100.0, b2: 160.0, b3: 220.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.42, ah: 0.06, af: 0.32, f_fric: 1700.0, b_fric: 800.0,
                nasal: 0.0, dur_ms: 68.0, is_plosive: true, is_vowel: false,
            },
            Self::T => PhonemeSpec {
                f1: 320.0, f2: 1750.0, f3: 2700.0, f4: 3600.0,
                b1: 120.0, b2: 180.0, b3: 240.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.38, af: 0.72, f_fric: 4600.0, b_fric: 1200.0,
                nasal: 0.0, dur_ms: 74.0, is_plosive: true, is_vowel: false,
            },
            Self::D => PhonemeSpec {
                f1: 300.0, f2: 1720.0, f3: 2650.0, f4: 3550.0,
                b1: 100.0, b2: 160.0, b3: 220.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.45, ah: 0.06, af: 0.36, f_fric: 4200.0, b_fric: 1100.0,
                nasal: 0.0, dur_ms: 64.0, is_plosive: true, is_vowel: false,
            },
            Self::K => PhonemeSpec {
                f1: 340.0, f2: 2050.0, f3: 2550.0, f4: 3450.0,
                b1: 120.0, b2: 180.0, b3: 240.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.40, af: 0.68, f_fric: 2500.0, b_fric: 800.0,
                nasal: 0.0, dur_ms: 78.0, is_plosive: true, is_vowel: false,
            },
            Self::G => PhonemeSpec {
                f1: 310.0, f2: 2000.0, f3: 2500.0, f4: 3400.0,
                b1: 100.0, b2: 160.0, b3: 220.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.45, ah: 0.06, af: 0.34, f_fric: 2400.0, b_fric: 750.0,
                nasal: 0.0, dur_ms: 66.0, is_plosive: true, is_vowel: false,
            },

            // Affricates
            Self::Ch => PhonemeSpec {
                f1: 350.0, f2: 1920.0, f3: 2650.0, f4: 3550.0,
                b1: 140.0, b2: 190.0, b3: 250.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.16, af: 0.80, f_fric: 3200.0, b_fric: 950.0,
                nasal: 0.0, dur_ms: 95.0, is_plosive: true, is_vowel: false,
            },
            Self::Jh => PhonemeSpec {
                f1: 330.0, f2: 1900.0, f3: 2600.0, f4: 3500.0,
                b1: 120.0, b2: 170.0, b3: 230.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.52, ah: 0.08, af: 0.50, f_fric: 3000.0, b_fric: 900.0,
                nasal: 0.0, dur_ms: 85.0, is_plosive: true, is_vowel: false,
            },

            // Pauses
            Self::Sil => PhonemeSpec {
                f1: 500.0, f2: 1500.0, f3: 2500.0, f4: 3500.0,
                b1: 120.0, b2: 150.0, b3: 200.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.0, af: 0.0, f_fric: 3000.0, b_fric: 800.0,
                nasal: 0.0, dur_ms: 40.0, is_plosive: false, is_vowel: false,
            },
            Self::ShortPause => PhonemeSpec {
                f1: 500.0, f2: 1500.0, f3: 2500.0, f4: 3500.0,
                b1: 120.0, b2: 150.0, b3: 200.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.0, af: 0.0, f_fric: 3000.0, b_fric: 800.0,
                nasal: 0.0, dur_ms: 175.0, is_plosive: false, is_vowel: false,
            },
            Self::LongPause => PhonemeSpec {
                f1: 500.0, f2: 1500.0, f3: 2500.0, f4: 3500.0,
                b1: 120.0, b2: 150.0, b3: 200.0,
                f1_end: 0.0, f2_end: 0.0, f3_end: 0.0,
                av: 0.0, ah: 0.0, af: 0.0, f_fric: 3000.0, b_fric: 800.0,
                nasal: 0.0, dur_ms: 340.0, is_plosive: false, is_vowel: false,
            },
        }
    }
}
