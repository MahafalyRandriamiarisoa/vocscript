pub mod capture;
pub mod coreaudio;
pub mod decode;
pub mod resample;

use anyhow::Result;
use std::path::Path;

/// Fréquence d'échantillonnage attendue par Whisper.
pub const SAMPLE_RATE: u32 = 16_000;

/// Écrit un WAV PCM 16 bits (mono ou multicanal, canaux non entrelacés en entrée).
pub fn write_wav(path: &Path, channels: &[&[f32]], rate: u32) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let spec = hound::WavSpec {
        channels: channels.len().max(1) as u16,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    let len = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    for i in 0..len {
        for c in channels {
            let s = c.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
            w.write_sample((s * i16::MAX as f32) as i16)?;
        }
    }
    w.finalize()?;
    Ok(())
}

/// Écrivain WAV incrémental (enregistrements longs : rien n'est perdu en cas d'arrêt brutal).
pub struct WavStream {
    w: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    pub frames: u64,
}

impl WavStream {
    pub fn create(path: &Path, channels: u16, rate: u32) -> Result<Self> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        Ok(Self { w: hound::WavWriter::create(path, spec)?, frames: 0 })
    }
    /// `frames` : échantillons entrelacés.
    pub fn write_interleaved(&mut self, samples: &[f32], channels: usize) -> Result<()> {
        for s in samples {
            self.w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
        }
        let before = self.frames / (SAMPLE_RATE as u64 * 5);
        self.frames += (samples.len() / channels.max(1)) as u64;
        // hound ne met à jour l'en-tête qu'au flush : on le fait toutes les ~5 s d'audio.
        if self.frames / (SAMPLE_RATE as u64 * 5) != before {
            self.w.flush()?;
        }
        Ok(())
    }
    pub fn finalize(self) -> Result<()> {
        self.w.finalize()?;
        Ok(())
    }
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

/// Supprime le silence en début et fin (détection d'énergie par fenêtres de 20 ms).
/// Renvoie (début, fin) en échantillons.
pub fn trim_silence(x: &[f32], rate: u32) -> (usize, usize) {
    let win = (rate as usize / 50).max(1);
    if x.len() < win * 2 {
        return (0, x.len());
    }
    let energies: Vec<f32> = x.chunks(win).map(rms).collect();
    let mut sorted = energies.clone();
    // total_cmp : un échantillon NaN (pilote défaillant, fichier abîmé) ne fait pas tout planter.
    sorted.sort_by(|a, b| a.total_cmp(b));
    let floor = sorted[sorted.len() / 10];
    let peak = sorted[sorted.len() - 1];
    let thr = (floor * 3.0).max(peak * 0.05).max(0.003);
    let first = energies.iter().position(|e| *e > thr).unwrap_or(0);
    let last = energies.iter().rposition(|e| *e > thr).unwrap_or(energies.len() - 1);
    // marge de 250 ms
    let pad = (rate as usize / 4) / win;
    let s = first.saturating_sub(pad) * win;
    let e = ((last + 1 + pad) * win).min(x.len());
    if s >= e { (0, x.len()) } else { (s, e) }
}

/// Indique si le signal contient vraisemblablement de la parole (énergie suffisante).
pub fn has_voice(x: &[f32], rate: u32) -> bool {
    let win = (rate as usize / 50).max(1);
    let active = x.chunks(win).filter(|c| rms(c) > 0.01).count();
    active * win >= rate as usize / 5 // au moins 200 ms d'énergie
}

/// Mesures d'une prise, pour expliquer pourquoi elle est ignorée (aucun contenu audio conservé).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TakeStats {
    /// Durée de l'audio reçu (d'après le nombre d'échantillons).
    pub audio_ms: u64,
    pub peak: f32,
    pub rms: f32,
    /// Premier échantillon non nul (|x| > 1e-4), en ms depuis le début ; None si tout est nul.
    pub first_sound_ms: Option<u64>,
    /// Durée des fenêtres de 20 ms au-dessus du seuil de `has_voice`.
    pub voiced_ms: u64,
}

/// Seuil sous lequel une prise est considérée comme du silence numérique (micro coupé).
pub const DIGITAL_SILENCE: f32 = 1e-4;

pub fn take_stats(x: &[f32], rate: u32) -> TakeStats {
    let rate = rate.max(1);
    let win = (rate as usize / 50).max(1);
    let ms = |n: usize| (n as f64 * 1000.0 / rate as f64) as u64;
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    let voiced = x.chunks(win).filter(|c| rms(c) > 0.01).map(|c| c.len()).sum::<usize>();
    TakeStats {
        audio_ms: ms(x.len()),
        peak,
        rms: rms(x),
        first_sound_ms: x.iter().position(|v| v.abs() > DIGITAL_SILENCE).map(ms),
        voiced_ms: ms(voiced),
    }
}

/// Normalise le volume (crête à ~0.9) pour les prises très faibles (« mode chuchoté »).
pub fn normalize_peak(x: &mut [f32]) {
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    if peak > 1e-4 && peak < 0.5 {
        let g = (0.9 / peak).min(20.0);
        for v in x.iter_mut() {
            *v *= g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(amp: f32, secs: f32) -> Vec<f32> {
        let n = (SAMPLE_RATE as f32 * secs) as usize;
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / SAMPLE_RATE as f32).sin()).collect()
    }

    #[test]
    fn stats_of_digital_silence() {
        let s = take_stats(&vec![0.0; 16000], SAMPLE_RATE);
        assert_eq!(s.audio_ms, 1000);
        assert_eq!(s.peak, 0.0);
        assert_eq!(s.first_sound_ms, None);
        assert_eq!(s.voiced_ms, 0);
    }

    #[test]
    fn stats_of_empty_take() {
        let s = take_stats(&[], SAMPLE_RATE);
        assert_eq!(s.audio_ms, 0);
        assert_eq!(s.first_sound_ms, None);
    }

    #[test]
    fn stats_of_faint_noise_and_loud_tone() {
        let faint = sine(0.002, 1.0);
        let s = take_stats(&faint, SAMPLE_RATE);
        assert_eq!(s.first_sound_ms, Some(0));
        assert_eq!(s.voiced_ms, 0);
        assert!(!has_voice(&faint, SAMPLE_RATE));

        let loud = sine(0.3, 1.0);
        let s = take_stats(&loud, SAMPLE_RATE);
        assert!((s.peak - 0.3).abs() < 0.01);
        assert!(s.voiced_ms >= 980, "{s:?}");
        assert!(has_voice(&loud, SAMPLE_RATE));
    }

    #[test]
    fn stats_first_sound_after_silence() {
        let mut x = vec![0.0; 8000]; // 500 ms de zéros (mise en route du Bluetooth)
        x.extend(sine(0.3, 0.5));
        let s = take_stats(&x, SAMPLE_RATE);
        assert_eq!(s.audio_ms, 1000);
        // le sinus commence par 0 : premier échantillon > 1e-4 juste après 500 ms
        assert!(matches!(s.first_sound_ms, Some(500..=501)), "{s:?}");
        assert!((480..=520).contains(&s.voiced_ms), "{s:?}");
    }
}
