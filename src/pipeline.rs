//! Chaîne de transcription de fichiers : décodage, découpe temporelle, attribution par canal,
//! Whisper, dictionnaire, métadonnées, webhooks, téléchargement d'URL.

use crate::asr::whisper::{AsrOutput, Engine, Hooks};
use crate::asr::{AsrOptions, Segment, Transcript};
use crate::audio::{SAMPLE_RATE, decode};
use crate::config::{Config, Dictionary, Webhook};
use crate::netguard;
use crate::text::dictionary;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, Default)]
pub struct Request {
    pub language: Option<String>,
    pub translate: bool,
    pub prompt: String,
    pub word_timestamps: bool,
    pub max_chars: usize,
    pub beam_size: u32,
    pub vad: bool,
    pub from: Option<f64>,
    pub to: Option<f64>,
    /// Some(noms) : transcrit chaque canal séparément et l'attribue au nom correspondant.
    pub channel_speakers: Option<Vec<String>>,
    pub title: Option<String>,
    pub drop_annotations: bool,
    /// Diarisation (une seule source) : étiquette les voix « Voix 1 », « Voix 2 » ou « Moi ».
    pub diarize: bool,
    /// Nombre de voix s'il est connu (sinon estimé).
    pub speakers: Option<usize>,
}

impl Request {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            language: Config::language_opt(&cfg.general.language),
            max_chars: cfg.transcribe.max_chars,
            beam_size: 5,
            vad: cfg.general.vad,
            ..Default::default()
        }
    }
}

pub type Progress = Box<dyn FnMut(i32) + Send>;

/// Rendre la main pendant une longue transcription (fin d'enregistrement du démon) : quand
/// `flag` est levé (une dictée attend), whisper s'arrête entre deux fenêtres de 30 s, `serve`
/// traite ce qui attend, puis la transcription reprend là où elle s'était arrêtée. Une seule
/// source seulement : la transcription canal par canal ne cède pas.
pub struct Yield<'a> {
    pub flag: Arc<AtomicBool>,
    pub serve: &'a mut dyn FnMut(),
}

pub fn transcribe_file(
    engine: &Engine,
    cfg: &Config,
    dict: &Dictionary,
    path: &Path,
    req: &Request,
    progress: Option<Progress>,
) -> Result<Transcript> {
    transcribe_file_yielding(engine, cfg, dict, path, req, progress, None)
}

/// Comme [`transcribe_file`], en cédant la main aux dictées (voir [`Yield`]).
pub fn transcribe_file_yielding(
    engine: &Engine,
    cfg: &Config,
    dict: &Dictionary,
    path: &Path,
    req: &Request,
    progress: Option<Progress>,
    yld: Option<Yield<'_>>,
) -> Result<Transcript> {
    let (t, finish) = transcribe_file_split(engine, cfg, dict, path, req, progress, yld)?;
    Ok(finish.run(t, dict))
}

/// Fin d'une transcription, sans Whisper : diarisation éventuelle (CPU, plusieurs minutes pour
/// une réunion), redécoupe des segments, horodatages, décalage `from`, dictionnaire. Séparée de
/// [`transcribe_file_split`] pour que le démon la fasse hors du fil du moteur : une dictée n'a
/// plus à attendre la fin de la diarisation d'une réunion.
pub struct Finish {
    /// Signal mono à diariser ; `None` : pas de diarisation (non demandée, canal par canal, vide).
    diarize: Option<Vec<f32>>,
    speakers: Option<usize>,
    threads: usize,
    max_chars: usize,
    word_timestamps: bool,
    start: f64,
    fuzzy_vocabulary: bool,
    fuzzy_threshold: f64,
    t0: Instant,
}

impl Finish {
    /// Une diarisation reste à faire (la partie longue de [`Finish::run`]).
    pub fn diarizes(&self) -> bool {
        self.diarize.is_some()
    }

    pub fn run(self, mut t: Transcript, dict: &Dictionary) -> Transcript {
        let mut segments = std::mem::take(&mut t.segments);
        if let Some(mono) = &self.diarize {
            let td = Instant::now();
            match crate::diarize::Diarizer::load(self.threads)
                .and_then(|mut d| crate::diarize::label(&mut d, mono, segments.clone(), self.speakers, None))
            {
                Ok((s, summary)) => {
                    segments = s;
                    eprintln!("   {summary} ({:.0} s)", td.elapsed().as_secs_f64());
                }
                Err(e) => eprintln!("diarisation : {e:#}"),
            }
        }
        segments = split_long_segments(segments, if self.max_chars > 0 { self.max_chars } else { 160 });
        if !self.word_timestamps {
            for s in segments.iter_mut() {
                s.words.clear();
            }
        }
        for s in segments.iter_mut() {
            s.start += self.start;
            s.end += self.start;
            for w in s.words.iter_mut() {
                w.start += self.start;
                w.end += self.start;
            }
            s.text = dictionary::apply(&s.text, dict, self.fuzzy_vocabulary, self.fuzzy_threshold);
        }
        t.segments = segments;
        t.processing_s = self.t0.elapsed().as_secs_f64();
        t
    }
}

/// Partie Whisper de [`transcribe_file_yielding`] : le transcript rendu attend encore
/// [`Finish::run`] (segments bruts, sans dictionnaire ni décalage `from`).
pub fn transcribe_file_split(
    engine: &Engine,
    cfg: &Config,
    dict: &Dictionary,
    path: &Path,
    req: &Request,
    progress: Option<Progress>,
    mut yld: Option<Yield<'_>>,
) -> Result<(Transcript, Finish)> {
    let t0 = Instant::now();
    let decoded = decode::decode_file(path, req.channel_speakers.is_some())?;
    let full_duration = decoded.duration_s();
    let start = req.from.unwrap_or(0.0).max(0.0);
    let end = req.to.unwrap_or(full_duration).min(full_duration);
    if end <= start {
        bail!("intervalle vide ({start:.1} s -> {end:.1} s)");
    }
    let (s_idx, e_idx) = ((start * SAMPLE_RATE as f64) as usize, (end * SAMPLE_RATE as f64) as usize);
    let channels: Vec<Vec<f32>> =
        decoded.channels.iter().map(|c| c[s_idx.min(c.len())..e_idx.min(c.len())].to_vec()).collect();
    drop(decoded);

    let opts = AsrOptions {
        language: req.language.clone(),
        translate: req.translate,
        prompt: dictionary::whisper_prompt(dict, &req.prompt),
        // toujours calculés : servent à redécouper les segments longs en phrases
        word_timestamps: true,
        max_len: req.max_chars,
        threads: cfg.threads(),
        vad: req.vad,
        beam_size: req.beam_size,
        drop_annotations: req.drop_annotations,
        adaptive_audio_ctx: false,
        vad_threshold: crate::asr::VAD_THRESHOLD,
    };

    let mut language = String::new();
    let mut segments: Vec<Segment> = Vec::new();
    let diarize_mono: Option<Vec<f32>>;
    let mut progress = progress;
    let per_channel = req.channel_speakers.is_some() && channels.len() >= 2;
    if per_channel {
        let names = req.channel_speakers.clone().unwrap_or_default();
        let n = channels.len();
        let shared = std::sync::Arc::new(std::sync::Mutex::new(progress.take()));
        for (ci, ch) in channels.iter().enumerate() {
            if crate::audio::rms(ch) < 1e-4 {
                continue; // canal muet
            }
            let sp = names.get(ci).cloned().unwrap_or_else(|| format!("Canal {}", ci + 1));
            let sh = shared.clone();
            let hooks = Hooks {
                progress: Some(Box::new(move |p| {
                    if let Some(cb) = sh.lock().unwrap().as_mut() {
                        cb(((ci as i32 * 100) + p) / n as i32);
                    }
                })),
                ..Default::default()
            };
            let out = engine.transcribe(ch, &opts, hooks)?;
            if language.is_empty() {
                language = out.language;
            }
            segments.extend(out.segments.into_iter().map(|mut s| {
                s.speaker = Some(sp.clone());
                s
            }));
        }
        segments.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
        segments = drop_bleed(segments, names.first().map(|s| s.as_str()));
        diarize_mono = None;
    } else {
        let mono = decode::mix_down(&channels);
        // diarisation : les mots doivent être bien placés pour couper aux changements de voix ;
        // copie du modèle avec DTW, le temps de cette transcription (la dictée garde le sien)
        let dtw_engine = if req.diarize && !engine.has_dtw() && engine.dtw_available() {
            match Engine::load_with(&engine.model_path, cfg.general.use_gpu, true) {
                Ok(e) => Some(e),
                Err(e) => {
                    eprintln!("horodatage DTW indisponible : {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let out = transcribe_mono(dtw_engine.as_ref().unwrap_or(engine), &mono, &opts, progress.take(), yld.as_mut())?;
        drop(dtw_engine);
        language = out.language;
        segments = out.segments;
        segments = split_long_segments(segments, if req.max_chars > 0 { req.max_chars } else { 160 });
        // la diarisation se fait dans `Finish::run`, sans le moteur
        diarize_mono = (req.diarize && !segments.is_empty()).then_some(mono);
    }

    let title = req
        .title
        .clone()
        .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or("transcription").to_string());
    let t = Transcript {
        id: None,
        title,
        source: path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().into_owned(),
        language,
        duration_s: end - start,
        model: engine.model_name.clone(),
        created_at: crate::store::now(),
        processing_s: t0.elapsed().as_secs_f64(),
        segments,
        summary: None,
    };
    let finish = Finish {
        diarize: diarize_mono,
        speakers: req.speakers,
        threads: cfg.threads(),
        max_chars: req.max_chars,
        word_timestamps: req.word_timestamps,
        start,
        fuzzy_vocabulary: cfg.cleanup.fuzzy_vocabulary,
        fuzzy_threshold: cfg.cleanup.fuzzy_threshold,
        t0,
    };
    Ok((t, finish))
}

/// Transcription d'une source, en cédant la main quand `yld` le demande : chaque passe reprend
/// à la fin du dernier segment de la précédente, la langue détectée au début est gardée.
fn transcribe_mono(
    engine: &Engine,
    samples: &[f32],
    opts: &AsrOptions,
    progress: Option<Progress>,
    yld: Option<&mut Yield<'_>>,
) -> Result<AsrOutput> {
    let Some(y) = yld else {
        return engine.transcribe(samples, opts, Hooks { progress, ..Default::default() });
    };
    let sr = SAMPLE_RATE as f64;
    let total = samples.len().max(1) as f64;
    let shared = Arc::new(Mutex::new(progress));
    let mut opts = opts.clone();
    let (mut offset, mut segments, mut language, mut may_yield) = (0usize, Vec::new(), String::new(), true);
    loop {
        let (base, sh) = (offset as f64 / sr, shared.clone());
        let (done, left) = (offset as f64 / total, (samples.len() - offset) as f64 / total);
        let hooks = Hooks {
            progress: Some(Box::new(move |p| {
                if let Some(cb) = sh.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    cb(((done + left * p as f64 / 100.0) * 100.0).round() as i32);
                }
            })),
            yield_flag: may_yield.then(|| y.flag.clone()),
            ..Default::default()
        };
        let out = engine.transcribe(&samples[offset..], &opts, hooks)?;
        if language.is_empty() && !out.language.is_empty() {
            language = out.language.clone();
            opts.language.get_or_insert_with(|| language.clone());
        }
        match out.stopped_at.map(|t| (t * sr) as usize) {
            Some(n) if n > (0.05 * sr) as usize => {
                segments.extend(out.segments.into_iter().map(|s| shifted(s, base)));
                offset = (offset + n).min(samples.len());
                (y.serve)();
                if offset >= samples.len() {
                    break;
                }
            }
            // arrêt sans avancée (cas limite) : la passe est refaite d'une traite
            Some(_) => may_yield = false,
            None => {
                segments.extend(out.segments.into_iter().map(|s| shifted(s, base)));
                break;
            }
        }
    }
    Ok(AsrOutput { segments, language, stopped_at: None })
}

fn shifted(mut s: Segment, by: f64) -> Segment {
    if by != 0.0 {
        s.start += by;
        s.end += by;
        for w in s.words.iter_mut() {
            w.start += by;
            w.end += by;
        }
    }
    s
}

/// Redécoupe les segments plus longs que `max_chars` aux fins de phrase (puis aux virgules),
/// à l'aide des horodatages des mots. Améliore la lisibilité des sous-titres et la synchro HTML.
pub fn split_long_segments(segs: Vec<Segment>, max_chars: usize) -> Vec<Segment> {
    let mut out = Vec::with_capacity(segs.len());
    for s in segs {
        if s.text.chars().count() <= max_chars || s.words.len() < 4 {
            out.push(s);
            continue;
        }
        let mut cur: Vec<crate::asr::Word> = Vec::new();
        let mut len = 0usize;
        let flush = |cur: &mut Vec<crate::asr::Word>, out: &mut Vec<Segment>, proto: &Segment| {
            if cur.is_empty() {
                return;
            }
            let text = cur.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            out.push(Segment {
                start: cur.first().unwrap().start.max(proto.start),
                end: cur.last().unwrap().end.min(proto.end).max(cur.first().unwrap().start),
                text,
                speaker: proto.speaker.clone(),
                words: std::mem::take(cur),
                no_speech_prob: proto.no_speech_prob,
                speaker_manual: proto.speaker_manual,
            });
        };
        let n = s.words.len();
        for (i, w) in s.words.iter().enumerate() {
            len += w.text.chars().count() + 1;
            cur.push(w.clone());
            let last_char = w.text.trim_end().chars().last().unwrap_or(' ');
            let remaining = n - i - 1;
            let sentence_end = matches!(last_char, '.' | '!' | '?' | '…') && len >= 25;
            let clause_end = matches!(last_char, ',' | ';' | ':') && len >= max_chars * 6 / 10;
            if remaining >= 2 && (sentence_end || clause_end || len >= max_chars) {
                flush(&mut cur, &mut out, &s);
                len = 0;
            }
        }
        flush(&mut cur, &mut out, &s);
    }
    out
}

/// Sans casque, le micro capte aussi l'interlocuteur : on retire les segments du canal
/// « local » qui doublonnent (même moment, texte proche) un segment d'un autre canal.
fn drop_bleed(segs: Vec<Segment>, local: Option<&str>) -> Vec<Segment> {
    let Some(local) = local else { return segs };
    let norm = |s: &str| crate::text::wer::normalize(s);
    let keep: Vec<bool> = segs
        .iter()
        .map(|a| {
            if a.speaker.as_deref() != Some(local) {
                return true;
            }
            !segs.iter().any(|b| {
                if b.speaker.as_deref() == Some(local) {
                    return false;
                }
                let overlap = (a.end.min(b.end) - a.start.max(b.start)).max(0.0);
                let dur = (a.end - a.start).max(0.1);
                overlap / dur > 0.5 && strsim::normalized_levenshtein(&norm(&a.text), &norm(&b.text)) > 0.6
            })
        })
        .collect();
    segs.into_iter().zip(keep).filter(|(_, k)| *k).map(|(s, _)| s).collect()
}

/// Télécharge l'audio d'une URL (YouTube, Vimeo, etc.) via yt-dlp.
pub fn fetch_url(url: &str, cfg: &Config, allow_network: bool) -> Result<PathBuf> {
    if cfg.general.local_only && !allow_network {
        bail!("mode local strict : le téléchargement d'URL nécessite --allow-network (ou general.local_only = false)");
    }
    let dir = crate::config::base_dir().join("downloads");
    std::fs::create_dir_all(&dir)?;
    eprintln!("téléchargement de l'audio : {url}");
    let out = std::process::Command::new("yt-dlp")
        .args([
            "-x",
            "--audio-format",
            "m4a",
            "--no-playlist",
            "--restrict-filenames",
            "--print",
            "after_move:filepath",
            "-o",
        ])
        .arg(dir.join("%(title).80s-%(id)s.%(ext)s"))
        .arg(url)
        .output()
        .context("yt-dlp introuvable (brew install yt-dlp)")?;
    if !out.status.success() {
        bail!("yt-dlp a échoué : {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let p = String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("").trim().to_string();
    let p = PathBuf::from(p);
    if !p.is_file() {
        bail!("fichier téléchargé introuvable");
    }
    Ok(p)
}

/// Envoie la transcription aux webhooks configurés (avec nouvelles tentatives).
pub fn send_webhooks(cfg: &Config, t: &Transcript) -> Vec<String> {
    let mut report = Vec::new();
    for wh in &cfg.webhooks {
        if wh.url.trim().is_empty() {
            continue;
        }
        match send_webhook(cfg, wh, t) {
            Ok(()) => report.push(format!("webhook OK : {}", wh.url)),
            Err(e) => report.push(format!("webhook ÉCHEC : {} : {e:#}", wh.url)),
        }
    }
    report
}

fn send_webhook(cfg: &Config, wh: &Webhook, t: &Transcript) -> Result<()> {
    netguard::check_url(&wh.url, cfg.general.local_only)?;
    let (body, ctype) = if wh.format == "markdown" {
        (crate::export::to_md(t, &Default::default()), "text/markdown; charset=utf-8")
    } else {
        (
            serde_json::to_string(
                &serde_json::json!({ "event": "transcript.completed", "transcript": t, "text": t.text() }),
            )?,
            "application/json",
        )
    };
    let agent: ureq::Agent =
        ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(20))).build().into();
    let mut last_err = None;
    for attempt in 0..=wh.retries {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(2u64.pow(attempt.min(5))));
        }
        let mut req = if wh.method.eq_ignore_ascii_case("put") { agent.put(&wh.url) } else { agent.post(&wh.url) };
        req = req.header("Content-Type", ctype);
        if let Some((k, v)) = wh.header.split_once(':') {
            req = req.header(k.trim(), v.trim());
        }
        match req.send(body.as_bytes()) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.map(anyhow::Error::from).unwrap_or_else(|| anyhow::anyhow!("échec")))
}
