//! Capture micro (et périphériques de bouclage type BlackHole) via cpal.

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Mesures en direct d'une capture, partagées avec l'interface : nombre d'échantillons reçus,
/// crête, micro utilisé et état « muet » lu à l'ouverture. Sans elles, un micro coupé ne se
/// découvrait qu'à la fin de la prise, quand il n'y avait plus rien à transcrire.
#[derive(Default)]
pub struct MicProbe {
    frames: AtomicU64,
    /// Crête depuis le début de la prise (bits d'un `f32` positif : l'ordre des bits est celui des valeurs).
    peak: AtomicU32,
    muted: AtomicBool,
    device: Mutex<String>,
    /// Instant où le flux du micro a commencé à tourner ; `None` : ouverture en cours.
    opened: Mutex<Option<std::time::Instant>>,
}

impl MicProbe {
    /// Nouvelle prise sur `device` ; le micro n'est pas encore ouvert (voir [`Self::mark_open`]).
    pub fn begin(&self, device: &str, muted: bool) {
        self.restart();
        self.muted.store(muted, Ordering::Relaxed);
        *self.device.lock().unwrap_or_else(|e| e.into_inner()) = device.to_string();
        *self.opened.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Le flux tourne : à partir de maintenant, une absence de signal veut dire quelque chose.
    pub fn mark_open(&self) {
        *self.opened.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }

    /// Instant d'ouverture du micro ; `None` tant qu'il s'ouvre (un casque Bluetooth, ou un Mac
    /// chargé, peut y mettre plusieurs secondes).
    pub fn opened_at(&self) -> Option<std::time::Instant> {
        *self.opened.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Remet les compteurs à zéro (micro gardé ouvert entre deux prises).
    pub fn restart(&self) {
        self.frames.store(0, Ordering::Relaxed);
        self.peak.store(0, Ordering::Relaxed);
    }

    fn feed(&self, frames: usize, peak: f32) {
        self.frames.fetch_add(frames as u64, Ordering::Relaxed);
        self.peak.fetch_max(peak.max(0.0).to_bits(), Ordering::Relaxed);
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }

    /// L'entrée était coupée (drapeau « muet » de macOS) à l'ouverture de la prise.
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn device(&self) -> String {
        self.device.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    pub channels: u16,
    pub rate: u32,
}

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| "?".into())
}

pub fn list_input_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_name = host.default_input_device().map(|d| device_name(&d));
    let mut v = Vec::new();
    for d in host.input_devices()? {
        let name = device_name(&d);
        let (channels, rate) = d.default_input_config().map(|c| (c.channels(), c.sample_rate())).unwrap_or((0, 0));
        v.push(DeviceInfo { is_default: Some(&name) == default_name.as_ref(), name, channels, rate });
    }
    Ok(v)
}

pub fn find_input_device(hint: &str) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if hint.trim().is_empty() {
        return host.default_input_device().ok_or_else(|| anyhow!("aucun périphérique d'entrée par défaut"));
    }
    let h = hint.to_lowercase();
    for d in host.input_devices()? {
        if device_name(&d).to_lowercase().contains(&h) {
            return Ok(d);
        }
    }
    Err(anyhow!("périphérique d'entrée introuvable : « {hint} » (voir `vocscript devices`)"))
}

/// Enregistreur : accumule le signal mono à la fréquence native du périphérique.
/// Le `Stream` cpal n'est pas `Send` : le Recorder doit rester dans le thread qui l'a créé.
pub struct Recorder {
    _stream: cpal::Stream,
    buf: Arc<Mutex<Vec<f32>>>,
    level: Arc<AtomicU32>,
    pub rate: u32,
    pub device: String,
    /// Mesures en direct (échantillons reçus, crête, état muet à l'ouverture).
    pub probe: Arc<MicProbe>,
}

impl Recorder {
    pub fn start(device_hint: &str) -> Result<Self> {
        Self::start_with_level(device_hint, Arc::new(AtomicU32::new(0)))
    }

    /// Comme `start`, en publiant le niveau RMS dans `level` (vu-mètre partagé avec l'interface).
    pub fn start_with_level(device_hint: &str, level: Arc<AtomicU32>) -> Result<Self> {
        Self::start_probed(device_hint, level, Arc::new(MicProbe::default()))
    }

    /// Comme `start_with_level`, avec des mesures partagées (`probe`) remises à zéro pour cette prise.
    pub fn start_probed(device_hint: &str, level: Arc<AtomicU32>, probe: Arc<MicProbe>) -> Result<Self> {
        let device = find_input_device(device_hint)?;
        let name = device_name(&device);
        probe.begin(&name, super::coreaudio::input_muted(device_hint, &name).unwrap_or(false));
        let cfg = device.default_input_config().context("configuration d'entrée")?;
        let rate = cfg.sample_rate();
        let channels = cfg.channels() as usize;
        let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(rate as usize * 30)));
        let err_fn = |e: cpal::Error| {
            let msg = e.to_string();
            // les débordements ponctuels (ouverture d'un second flux, charge) sont sans conséquence
            if !msg.contains("underrun or overrun") {
                eprintln!("[audio] erreur de flux : {msg}");
            }
        };
        let stream_cfg: cpal::StreamConfig = cfg.into();
        macro_rules! build {
            ($t:ty) => {{
                let b = buf.clone();
                let l = level.clone();
                let p = probe.clone();
                device.build_input_stream(
                    stream_cfg.clone(),
                    move |data: &[$t], _: &_| push_frames(data, channels, &b, &l, &p),
                    err_fn,
                    None,
                )?
            }};
        }
        let stream = match cfg.sample_format() {
            SampleFormat::F32 => build!(f32),
            SampleFormat::I16 => build!(i16),
            SampleFormat::I32 => build!(i32),
            SampleFormat::U16 => build!(u16),
            SampleFormat::I8 => build!(i8),
            SampleFormat::U8 => build!(u8),
            f => return Err(anyhow!("format d'échantillon non géré : {f:?}")),
        };
        stream.play().context("démarrage de la capture (permission micro accordée ?)")?;
        probe.mark_open();
        Ok(Self { _stream: stream, buf, level, rate, device: name, probe })
    }

    /// Relit le drapeau « muet » de l'entrée (micro gardé ouvert : il a pu changer depuis).
    pub fn muted_now(&self, device_hint: &str) -> bool {
        super::coreaudio::input_muted(device_hint, &self.device).unwrap_or(false)
    }

    /// Récupère (et vide) les échantillons accumulés.
    pub fn drain(&self) -> Vec<f32> {
        std::mem::take(&mut *self.buf.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Vide le tampon sans le renvoyer (micro gardé ouvert entre deux dictées).
    pub fn clear(&self) {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Niveau RMS récent (0..1).
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

fn push_frames<T>(data: &[T], channels: usize, buf: &Arc<Mutex<Vec<f32>>>, level: &Arc<AtomicU32>, probe: &MicProbe)
where
    T: Sample,
    f32: FromSample<T>,
{
    let ch = channels.max(1);
    let mut sq = 0f32;
    let mut peak = 0f32;
    let mut n = 0usize;
    {
        let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
        for frame in data.chunks_exact(ch) {
            let s = frame.iter().map(|x| f32::from_sample(*x)).sum::<f32>() / ch as f32;
            sq += s * s;
            peak = peak.max(s.abs());
            n += 1;
            b.push(s);
        }
    }
    if n > 0 {
        level.store((sq / n as f32).sqrt().to_bits(), Ordering::Relaxed);
        probe.feed(n, peak);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_counts_frames_and_keeps_the_peak() {
        let p = MicProbe::default();
        p.begin("Casque", true);
        assert!(p.muted());
        assert!(p.opened_at().is_none(), "pas ouvert tant que le flux ne tourne pas");
        p.mark_open();
        assert!(p.opened_at().is_some());
        assert_eq!((p.frames(), p.peak()), (0, 0.0));
        p.feed(160, 0.0);
        p.feed(160, 0.25);
        p.feed(160, 0.1);
        assert_eq!(p.frames(), 480);
        assert_eq!(p.peak(), 0.25);
        assert_eq!(p.device(), "Casque");
        p.restart();
        assert_eq!((p.frames(), p.peak()), (0, 0.0));
        assert!(p.muted(), "restart garde le micro et son état");
        p.begin("Micro MacBook Pro", false);
        assert!(!p.muted());
        assert!(p.opened_at().is_none(), "une nouvelle prise repart d'un micro à ouvrir");
    }

    #[test]
    fn push_frames_feeds_level_and_probe() {
        let (buf, level, probe) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicU32::new(0)), MicProbe::default());
        push_frames(&[0.0f32, 0.0, 0.5, -0.5], 2, &buf, &level, &probe); // stéréo : 2 trames
        assert_eq!(buf.lock().unwrap().len(), 2);
        assert_eq!(probe.frames(), 2);
        push_frames(&[0.2f32, -0.4], 1, &buf, &level, &probe);
        assert_eq!(probe.frames(), 4);
        assert!((probe.peak() - 0.4).abs() < 1e-6);
    }
}
