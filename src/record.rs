//! Enregistrement long (réunion, entretien) : micro + audio système optionnel (périphérique de
//! bouclage type BlackHole) en WAV stéréo 16 kHz (G = micro, D = système), aperçu en direct,
//! puis passe de transcription complète avec attribution par canal.

use crate::asr::{AsrOptions, fmt_clock};
use crate::audio::capture::Recorder;
use crate::audio::resample::Resampler;
use crate::audio::{SAMPLE_RATE, WavStream};
use crate::config::{Config, Dictionary};
use crate::{export, pipeline, store, text};
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Args, Clone)]
pub struct RecordArgs {
    /// Fichier WAV de sortie (défaut : dossier audio de vocscript, horodaté).
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Périphérique micro (fragment du nom).
    #[arg(long, default_value = "")]
    pub mic: String,
    /// Capture aussi l'audio système via ce périphérique de bouclage (ex. "BlackHole").
    #[arg(long, num_args = 0..=1, default_missing_value = "blackhole")]
    pub system: Option<String>,
    /// Aperçu de la transcription en direct (modèle chargé pendant l'enregistrement).
    #[arg(long)]
    pub live: bool,
    /// Transcrit l'enregistrement à la fin.
    #[arg(short, long)]
    pub transcribe: bool,
    /// Formats d'export de la transcription finale.
    #[arg(short, long, value_delimiter = ',')]
    pub formats: Vec<String>,
    /// Titre de la réunion.
    #[arg(long)]
    pub title: Option<String>,
    /// Durée maximale (minutes).
    #[arg(long, default_value_t = 240)]
    pub max_minutes: u64,
    /// Arrêt automatique après N minutes de silence (0 = jamais).
    #[arg(long, default_value_t = 0)]
    pub stop_after_silence: u64,
    /// Synthèse LLM à la fin (resume, actions...).
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(short, long)]
    pub model: Option<String>,
}

pub fn run(cfg: &Config, a: RecordArgs) -> Result<()> {
    let started_at = chrono::Local::now();
    let out = a.output.clone().unwrap_or_else(|| {
        crate::config::audio_dir().join(format!("enregistrement-{}.wav", chrono::Local::now().format("%Y%m%d-%H%M%S")))
    });
    let mic_hint = if a.mic.is_empty() { cfg.dictation.input_device.clone() } else { a.mic.clone() };
    let mic = Recorder::start(&mic_hint)?;
    let sys = match &a.system {
        Some(h) => Some(
            Recorder::start(h)
                .context("périphérique d'audio système (installez BlackHole et créez un périphérique multi-sortie)")?,
        ),
        None => None,
    };
    let channels: u16 = if sys.is_some() { 2 } else { 1 };
    let mut wav = WavStream::create(&out, channels, SAMPLE_RATE)?;
    let mut rs_mic = Resampler::new(mic.rate, SAMPLE_RATE);
    let mut rs_sys = sys.as_ref().map(|s| Resampler::new(s.rate, SAMPLE_RATE));
    let (mut q_mic, mut q_sys): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());

    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        ctrlc::set_handler(move || s.store(true, Ordering::SeqCst)).ok();
    }
    eprintln!(
        "enregistrement : {}{} -> {}\n   Ctrl+C pour arrêter.",
        mic.device,
        sys.as_ref().map(|s| format!(" + {}", s.device)).unwrap_or_default(),
        out.display()
    );

    // Aperçu en direct : un thread transcrit des blocs de ~8 s pendant la capture.
    let live_tx = if a.live {
        let (tx, rx) = std::sync::mpsc::channel::<(f64, Vec<f32>)>();
        let c = cfg.clone();
        let model = a.model.clone();
        std::thread::spawn(move || {
            let engine = match crate::load_engine(&c, model.as_deref()) {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("aperçu indisponible : {e:#}");
                    return;
                }
            };
            let dict = Dictionary::load().unwrap_or_default();
            let opts = AsrOptions {
                language: Config::language_opt(&c.general.language),
                prompt: text::dictionary::whisper_prompt(&dict, ""),
                threads: c.threads(),
                vad: true,
                beam_size: 0,
                drop_annotations: true,
                adaptive_audio_ctx: c.dictation.fast_encoder,
                ..Default::default()
            };
            while let Ok((t0, chunk)) = rx.recv() {
                if !crate::audio::has_voice(&chunk, SAMPLE_RATE) {
                    continue;
                }
                if let Ok(o) = engine.transcribe(&chunk, &opts, Default::default()) {
                    for s in o.segments {
                        eprintln!("  [{}] {}", fmt_clock(t0 + s.start), s.text.trim());
                    }
                }
            }
        });
        Some(tx)
    } else {
        None
    };

    let started = Instant::now();
    let mut live_buf: Vec<f32> = Vec::new();
    let mut live_t0 = 0.0f64;
    let mut last_voice = Instant::now();
    let mut last_status = Instant::now();
    let max = Duration::from_secs(a.max_minutes.max(1) * 60);
    while !stop.load(Ordering::SeqCst) && started.elapsed() < max {
        std::thread::sleep(Duration::from_millis(200));
        rs_mic.push(&mic.drain(), &mut q_mic);
        if let (Some(s), Some(r)) = (&sys, rs_sys.as_mut()) {
            r.push(&s.drain(), &mut q_sys);
        }
        // écriture des trames disponibles (stéréo : on aligne les deux files)
        let n = if channels == 2 { q_mic.len().min(q_sys.len()) } else { q_mic.len() };
        if n == 0 {
            continue;
        }
        let mixed: Vec<f32>;
        if channels == 2 {
            let mut inter = Vec::with_capacity(n * 2);
            for i in 0..n {
                inter.push(q_mic[i]);
                inter.push(q_sys[i]);
            }
            wav.write_interleaved(&inter, 2)?;
            mixed = (0..n).map(|i| (q_mic[i] + q_sys[i]) * 0.5).collect();
            q_sys.drain(..n);
        } else {
            wav.write_interleaved(&q_mic[..n], 1)?;
            mixed = q_mic[..n].to_vec();
        }
        q_mic.drain(..n);
        if crate::audio::rms(&mixed) > 0.01 {
            last_voice = Instant::now();
        }
        if let Some(tx) = &live_tx {
            live_buf.extend_from_slice(&mixed);
            if live_buf.len() >= SAMPLE_RATE as usize * 8 {
                // coupe dans le passage le plus calme des 3 dernières secondes (évite de couper un mot)
                let cut = quiet_cut(&live_buf);
                let rest = live_buf.split_off(cut);
                let chunk = std::mem::replace(&mut live_buf, rest);
                let len = chunk.len() as f64 / SAMPLE_RATE as f64;
                let _ = tx.send((live_t0, chunk));
                live_t0 += len;
            }
        }
        if a.stop_after_silence > 0 && last_voice.elapsed() > Duration::from_secs(a.stop_after_silence * 60) {
            eprintln!("silence prolongé : arrêt automatique");
            break;
        }
        if !a.live && last_status.elapsed() > Duration::from_secs(1) {
            eprint!(
                "\r   {}  niveau micro {:>5.1} dB   ",
                fmt_clock(started.elapsed().as_secs_f64()),
                20.0 * mic.level().max(1e-6).log10()
            );
            last_status = Instant::now();
        }
    }
    drop(live_tx);
    let frames = wav.frames;
    wav.finalize()?;
    drop(mic);
    drop(sys);
    eprintln!("\nterminé : {} enregistrées : {}", fmt_clock(frames as f64 / SAMPLE_RATE as f64), out.display());

    if a.transcribe || a.summary.is_some() {
        let dict = Dictionary::load()?;
        let engine = crate::load_engine(cfg, a.model.as_deref())?;
        let mut req = pipeline::Request::from_config(cfg);
        req.title = a.title.clone();
        if channels == 2 {
            req.channel_speakers = Some(cfg.transcribe.channel_speakers.clone());
        } else {
            req.diarize = cfg.transcribe.diarize && crate::diarize::models_present();
        }
        eprintln!("transcription complète…");
        let mut t = pipeline::transcribe_file(&engine, cfg, &dict, &out, &req, None)?;
        let kind = a.summary.as_deref().unwrap_or("");
        let (subject, notes) = text::topic::summarize_and_subject(&cfg.for_recordings(), &mut t, &dict, kind);
        for n in notes {
            eprintln!("{n}");
        }
        if a.title.is_none() {
            t.title = subject.title.clone();
        }
        if cfg.history.enabled {
            t.id = Some(store::Store::open()?.insert_transcript(&t)?);
        }
        let formats = if a.formats.is_empty() {
            export::parse_formats(&cfg.transcribe.formats)?
        } else {
            export::parse_formats(&a.formats)?
        };
        let dir = out.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        let stem = out.file_stem().and_then(|s| s.to_str()).unwrap_or("enregistrement").to_string();
        for p in export::write_all(&t, &formats, &dir, &stem, &Default::default())? {
            println!("{}", p.display());
        }
        match crate::depot::write(cfg, &t, &subject, &started_at, Some(&out), Some(&dir)) {
            Ok(Some(p)) => println!("{}", p.display()),
            Ok(None) => {}
            Err(e) => eprintln!("dépotoir : {e:#}"),
        }
        for l in pipeline::send_webhooks(cfg, &t) {
            eprintln!("{l}");
        }
    }
    Ok(())
}

/// Position de coupe : fenêtre de 100 ms la plus calme dans les 3 dernières secondes.
pub(crate) fn quiet_cut(buf: &[f32]) -> usize {
    let win = SAMPLE_RATE as usize / 10;
    let start = buf.len().saturating_sub(SAMPLE_RATE as usize * 3);
    let mut best = (f32::MAX, buf.len());
    let mut i = start;
    while i + win <= buf.len() {
        let e = crate::audio::rms(&buf[i..i + win]);
        if e < best.0 {
            best = (e, i + win / 2);
        }
        i += win / 2;
    }
    best.1
}
