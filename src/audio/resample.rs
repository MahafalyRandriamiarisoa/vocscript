//! Rééchantillonneur polyphase à sinc fenêtrée (Kaiser), en flux continu.
//!
//! Suffisant et rapide pour la parole (cible 16 kHz) ; fonctionne par blocs, ce qui évite de
//! garder en mémoire un long fichier à sa fréquence d'origine.

const HALF_TAPS: usize = 16; // passages par zéro de chaque côté
const PHASES: usize = 512;

pub struct Resampler {
    ratio: f64, // in_rate / out_rate
    passthrough: bool,
    table: Vec<f32>, // PHASES+1 lignes de 2*HALF_TAPS coefficients
    buf: Vec<f32>,   // échantillons d'entrée en attente
    buf_start: u64,  // index absolu (entrée) du premier échantillon de buf
    next_out: u64,   // index absolu du prochain échantillon de sortie
    total_in: u64,
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let y = x * x / 4.0;
    for k in 1..50 {
        term *= y / (k as f64 * k as f64);
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let ratio = in_rate as f64 / out_rate as f64;
        let passthrough = in_rate == out_rate;
        // Coupure à 90 % de la Nyquist la plus basse.
        let cutoff = 0.90 * (1.0f64).min(1.0 / ratio);
        let beta = 8.0;
        let taps = 2 * HALF_TAPS;
        let mut table = vec![0f32; (PHASES + 1) * taps];
        let i0b = bessel_i0(beta);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let mut sum = 0.0;
            let row = &mut table[p * taps..(p + 1) * taps];
            for (k, c) in row.iter_mut().enumerate() {
                // position relative de l'échantillon k par rapport au point d'interpolation
                let x = (k as f64 - (HALF_TAPS as f64 - 1.0)) - frac;
                let s = if x.abs() < 1e-9 {
                    cutoff
                } else {
                    (std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
                };
                let t = x / HALF_TAPS as f64;
                let w = if t.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - t * t).sqrt()) / i0b };
                let v = s * w;
                *c = v as f32;
                sum += v;
            }
            // normalisation du gain DC
            if sum.abs() > 1e-9 {
                for c in row.iter_mut() {
                    *c = (*c as f64 / sum) as f32;
                }
            }
        }
        Self { ratio, passthrough, table, buf: Vec::new(), buf_start: 0, next_out: 0, total_in: 0 }
    }

    /// Ajoute des échantillons et renvoie les échantillons de sortie disponibles.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.total_in += input.len() as u64;
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        self.produce(out, false);
    }

    /// Vide le tampon (complète avec des zéros) en fin de flux.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.passthrough {
            return;
        }
        self.buf.extend(std::iter::repeat_n(0.0, HALF_TAPS * 2 + 2));
        self.produce(out, true);
    }

    fn produce(&mut self, out: &mut Vec<f32>, flushing: bool) {
        let taps = 2 * HALF_TAPS;
        let expected_total = (self.total_in as f64 / self.ratio).floor() as u64;
        loop {
            if flushing && self.next_out >= expected_total {
                break;
            }
            let pos = self.next_out as f64 * self.ratio;
            let ipos = pos.floor() as u64;
            let frac = pos - ipos as f64;
            // premier échantillon utilisé : ipos - (HALF_TAPS-1)
            let first = ipos as i64 - (HALF_TAPS as i64 - 1);
            let last = first + taps as i64; // exclusif
            if last as u64 > self.buf_start + self.buf.len() as u64 {
                break; // pas assez d'entrée
            }
            let phase = (frac * PHASES as f64).round() as usize;
            let coeffs = &self.table[phase * taps..(phase + 1) * taps];
            let mut acc = 0f32;
            for (k, c) in coeffs.iter().enumerate() {
                let idx = first + k as i64;
                if idx >= self.buf_start as i64 {
                    acc += c * self.buf[(idx as u64 - self.buf_start) as usize];
                }
            }
            out.push(acc);
            self.next_out += 1;
        }
        // libère l'entrée qui ne servira plus
        let pos = self.next_out as f64 * self.ratio;
        let keep_from = (pos.floor() as i64 - HALF_TAPS as i64).max(self.buf_start as i64) as u64;
        let drop = (keep_from - self.buf_start) as usize;
        if drop > 0 && drop <= self.buf.len() {
            self.buf.drain(..drop);
            self.buf_start = keep_from;
        }
    }
}

/// Rééchantillonne d'un seul tenant.
pub fn resample(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    if in_rate == out_rate {
        return input.to_vec();
    }
    let mut r = Resampler::new(in_rate, out_rate);
    let mut out = Vec::with_capacity((input.len() as f64 * out_rate as f64 / in_rate as f64) as usize + 8);
    for chunk in input.chunks(16384) {
        r.push(chunk, &mut out);
    }
    r.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n).map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()).collect()
    }

    fn dominant_freq(x: &[f32], rate: u32) -> f32 {
        // passages par zéro
        let mut z = 0;
        for w in x.windows(2) {
            if (w[0] <= 0.0) != (w[1] <= 0.0) {
                z += 1;
            }
        }
        z as f32 / 2.0 / (x.len() as f32 / rate as f32)
    }

    #[test]
    fn length_and_frequency_48k() {
        let x = sine(440.0, 48000, 2.0);
        let y = resample(&x, 48000, 16000);
        assert_eq!(y.len(), 32000);
        let f = dominant_freq(&y[1000..31000], 16000);
        assert!((f - 440.0).abs() < 3.0, "freq {f}");
    }

    #[test]
    fn length_44100_and_streaming_equivalence() {
        let x = sine(1000.0, 44100, 1.5);
        let a = resample(&x, 44100, 16000);
        let mut r = Resampler::new(44100, 16000);
        let mut b = Vec::new();
        for c in x.chunks(777) {
            r.push(c, &mut b);
        }
        r.finish(&mut b);
        assert_eq!(a.len(), (x.len() as f64 * 16000.0 / 44100.0).floor() as usize);
        assert_eq!(a.len(), b.len());
        for (p, q) in a.iter().zip(b.iter()) {
            assert!((p - q).abs() < 1e-5);
        }
        let f = dominant_freq(&a[500..a.len() - 500], 16000);
        assert!((f - 1000.0).abs() < 5.0, "freq {f}");
    }

    #[test]
    fn attenuates_above_nyquist() {
        // 12 kHz à 48 kHz doit quasiment disparaître à 16 kHz (Nyquist 8 kHz).
        let x = sine(12000.0, 48000, 1.0);
        let y = resample(&x, 48000, 16000);
        let rms = (y[200..y.len() - 200].iter().map(|v| v * v).sum::<f32>() / (y.len() - 400) as f32).sqrt();
        assert!(rms < 0.02, "rms {rms}");
    }
}
