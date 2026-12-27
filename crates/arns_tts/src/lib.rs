//! **ArnsTTS** — 100% Pure-Rust `#![no_std]` Klatt-80 / LF-Glottal Formant Speech & Singing Synthesizer.
//!
//! Features:
//! - Bilingual French & English Grapheme-to-Phoneme (G2P) with auto-detection & number expansion
//! - Prosody engine (declination, rising questions, exclamations, natural clause pauses)
//! - Inline Singing Mode (`[C4]do [D4]re [E4]mi [G4:2]sol`)
//! - 5-formant Klatt-80 cascade + nasal pole/zero + parallel frication branch at 48 kHz
//! - 8 studio voice presets (Studio Male, Studio Female, Aria AI, GLaDOS, Whisper, Radio HQ, Deep Bass, Choir 3x)
//! - Stereo Schroeder reverb + 100 Hz live visualizer telemetry + 48 kHz Stereo WAV encoder

#![no_std]

extern crate alloc;

pub mod g2p;
pub mod phoneme;
pub mod synth;
pub mod wav;

pub use g2p::{Lang, PhonemeEvent, detect_lang, text_to_phonemes};
pub use phoneme::Phoneme;
pub use synth::{FrameTelemetry, SAMPLE_RATE, SynthConfig, SynthOutput, TELEMETRY_STEP, VoicePreset, synthesize};
pub use wav::encode_wav_stereo_48k;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_lang_french_and_english() {
        assert_eq!(detect_lang("Bonjour les amis, comment allez-vous?"), Lang::Fr);
        assert_eq!(detect_lang("Hello world, this is a pure Rust operating system."), Lang::En);
    }

    #[test]
    fn text_to_phonemes_generates_events() {
        let (_, evs) = text_to_phonemes("Hello ArnsOS", Lang::En);
        assert!(!evs.is_empty());
        let (_, fr) = text_to_phonemes("Bonjour ArnsOS", Lang::Fr);
        assert!(!fr.is_empty());
    }

    #[test]
    fn encode_wav_header_is_valid_riff_wave() {
        let pcm = [0i16, 1000, -1000, 500];
        let wav = encode_wav_stereo_48k(&pcm);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(wav.len(), 44 + pcm.len() * 2);
    }
}
