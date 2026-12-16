//! Écoute continue. Le micro reste ouvert ; la parole est repérée sur le Mac (seuil d'énergie
//! adaptatif, puis Silero VAD), recollée en fenêtres de 28 s au plus et transcrite sur ce Mac.
//! Une conversation se clôt après `gap_minutes` de silence : sa transcription part dans le
//! dépôt et l'historique.
//!
//! L'audio ne touche jamais le disque : il vit en mémoire le temps d'être transcrit.
//! Les journaux ne contiennent jamais le texte (seulement sujet, durée, nombre de mots).

use crate::asr::whisper::{Engine, Vad};
use crate::asr::{AsrOptions, Segment, Transcript, is_annotation, is_hallucination};
use crate::audio::{SAMPLE_RATE, capture::Recorder, resample::Resampler};
use crate::config::{Config, Dictionary};
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use clap::Args;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Retard de l'audio sur l'horloge au-delà duquel on suppose une mise en veille (s).
const CLOCK_JUMP_S: f64 = 8.0;
const SR: f64 = SAMPLE_RATE as f64;
/// Trame d'analyse : 20 ms.
const FRAME: usize = SAMPLE_RATE as usize / 50;
const PREROLL_S: f64 = 0.5;
/// Fin d'une prise de parole : 1 s sous le seuil.
const HANG_S: f64 = 1.0;
/// Prise plus longue : coupée au passage le plus calme.
const MAX_TAKE_S: f64 = 28.0;
/// Fenêtre envoyée à Whisper (≤ 30 s : une fenêtre courte coûte autant qu'une pleine).
const WINDOW_S: f64 = 28.0;
/// Fenêtre partielle envoyée après ce silence (le texte n'attend pas la fin de la conversation).
const FLUSH_IDLE_S: f64 = 12.0;
/// Silence inséré entre deux morceaux de parole recollés.
const PIECE_GAP_S: f64 = 0.3;
/// En dessous (après VAD), ce n'était pas de la parole.
const MIN_SPEECH_S: f64 = 0.5;
const MIN_RMS: f32 = 0.003;
/// Voisé : énergie au-dessus de 2,5 × le fond sonore…
const FLOOR_RATIO: f32 = 2.5;
/// … le fond étant le minimum glissant de l'énergie sur 5 s (la parole a toujours des creux ;
/// un ventilateur ou une clim n'en a pas, il devient le fond).
const FLOOR_WIN: u64 = 250;
/// Modèle local de secours déchargé après ce délai sans travail.
const LOCAL_IDLE: Duration = Duration::from_secs(300);

#[derive(Args, Debug, Clone, Default)]
pub struct ListenArgs {
    /// Lit ce fichier audio à la place du micro (essai sans micro ni haut-parleurs).
    #[arg(long)]
    pub file: Option<PathBuf>,
    /// Avec --file : lecture à vitesse réelle.
    #[arg(long)]
    pub realtime: bool,
    /// Silence qui clôt une conversation, en minutes (remplace [listen] gap_minutes).
    #[arg(long)]
    pub gap: Option<f64>,
    /// Micro (remplace [listen] input_device).
    #[arg(long)]
    pub mic: Option<String>,
    /// N'écrit rien (ni dépôt ni historique) : affiche seulement.
    #[arg(long)]
    pub dry_run: bool,
}

/// Ce que l'écoute signale (journal, notifications, terminal).
#[derive(Debug, Clone)]
pub enum Event {
    Started {
        device: String,
        backend: String,
    },
    /// Texte reconnu (affiché par la CLI seulement ; le démon ne l'écrit nulle part).
    Text {
        at: DateTime<Local>,
        text: String,
    },
    Deposited {
        title: String,
        duration_s: f64,
        words: usize,
        path: Option<PathBuf>,
    },
    Skipped {
        duration_s: f64,
        words: usize,
    },
    Warning(String),
    Stopped,
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// Écoute en cours : `stop` la termine (la conversation en cours est transcrite et déposée),
/// `paused` ignore le micro (dictée Fn, enregistrement Fn+Espace).
pub struct Handle {
    pub stop: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    /// Conversation en cours, voir `busy()`.
    busy: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Une conversation n'est pas encore déposée : quelqu'un parle, des fenêtres attendent leur
    /// transcription, ou le dépôt (compte rendu compris) tourne encore. Une relance attend.
    pub fn busy(&self) -> bool {
        !self.is_finished() && self.busy.load(Ordering::SeqCst)
    }

    /// Arrête et attend la fin (au plus `timeout`) ; renvoie vrai si tout est terminé.
    pub fn stop_and_wait(mut self, timeout: Duration) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        let Some(t) = self.thread.take() else { return true };
        let until = Instant::now() + timeout;
        while !t.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
        if t.is_finished() {
            let _ = t.join();
            true
        } else {
            false
        }
    }
}

/// Micro de l'écoute : celui de la config, sinon le micro intégré du Mac (un casque Bluetooth
/// dont on ouvre le micro passe en mode appel : son dégradé pour la musique), sinon le défaut.
pub fn pick_device(hint: &str) -> String {
    if !hint.trim().is_empty() {
        return hint.to_string();
    }
    crate::audio::capture::list_input_devices()
        .ok()
        .and_then(|v| v.into_iter().find(|d| d.name.to_lowercase().contains("macbook")))
        .map(|d| d.name)
        .unwrap_or_default()
}

pub fn spawn(cfg: Config, args: ListenArgs, sink: Sink) -> Handle {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let busy = Arc::new(AtomicBool::new(false));
    let (s, p, b) = (stop.clone(), paused.clone(), busy.clone());
    let thread = std::thread::Builder::new()
        .name("listen".into())
        .spawn(move || {
            if let Err(e) = run_loop(&cfg, &args, &s, &p, &b, &sink) {
                sink(Event::Warning(format!("écoute continue arrêtée : {e:#}")));
            }
            b.store(false, Ordering::SeqCst);
            sink(Event::Stopped);
        })
        .expect("thread d'écoute");
    Handle { stop, paused, busy, thread: Some(thread) }
}

/// `vocscript listen` : écoute au premier plan (Ctrl+C pour terminer et déposer).
pub fn run_cli(cfg: &Config, args: ListenArgs) -> Result<()> {
    let sink: Sink = Arc::new(|e| match e {
        Event::Started { device, backend } => {
            eprintln!("écoute continue : {device} → {backend}  (Ctrl+C pour terminer)")
        }
        Event::Text { at, text } => println!("[{}] {}", at.format("%H:%M:%S"), text.trim()),
        Event::Deposited { title, duration_s, words, path } => eprintln!(
            "déposé : {title} — {} — {words} mots{}",
            crate::asr::fmt_clock(duration_s),
            path.map(|p| format!(" → {}", p.display())).unwrap_or_default()
        ),
        Event::Skipped { duration_s, words } => {
            eprintln!("·  conversation ignorée ({words} mot(s), {})", crate::asr::fmt_clock(duration_s))
        }
        Event::Warning(w) => eprintln!("attention : {w}"),
        Event::Stopped => {}
    });
    let h = spawn(cfg.clone(), args, sink);
    {
        let s = h.stop.clone();
        ctrlc::set_handler(move || s.store(true, Ordering::SeqCst)).ok();
    }
    while !h.thread.as_ref().is_none_or(|t| t.is_finished()) {
        std::thread::sleep(Duration::from_millis(200));
    }
    h.stop_and_wait(Duration::from_secs(1));
    Ok(())
}

// ---------------------------------------------------------------------------
// Détection des prises de parole (énergie, seuil adaptatif)
// ---------------------------------------------------------------------------

/// Découpe le flux 16 kHz en prises de parole candidates `(début en s, échantillons)`.
/// Bon marché : Silero VAD ne tourne ensuite que sur ces candidates.
pub struct Gate {
    /// (n° de trame, énergie) croissantes : minimum glissant en O(1)
    lows: VecDeque<(u64, f32)>,
    nframe: u64,
    pos: u64,
    partial: Vec<f32>,
    ring: VecDeque<f32>,
    recent: VecDeque<bool>,
    take: Vec<f32>,
    take_t0: f64,
    in_speech: bool,
    quiet: usize,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub fn new() -> Self {
        Self {
            lows: VecDeque::new(),
            nframe: 0,
            pos: 0,
            partial: Vec::new(),
            ring: VecDeque::new(),
            recent: VecDeque::new(),
            take: Vec::new(),
            take_t0: 0.0,
            in_speech: false,
            quiet: 0,
        }
    }

    /// Une prise est en cours (quelqu'un parle, peut-être depuis 20 s) : la conversation n'est
    /// pas inactive même si rien n'est encore sorti.
    pub fn speaking(&self) -> bool {
        self.in_speech
    }

    /// Temps écoulé (s) depuis le début du flux.
    pub fn now(&self) -> f64 {
        (self.pos as f64 + self.partial.len() as f64) / SR
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<(f64, Vec<f32>)> {
        let mut out = Vec::new();
        self.partial.extend_from_slice(x);
        let n = self.partial.len() / FRAME * FRAME;
        let frames: Vec<f32> = self.partial.drain(..n).collect();
        for f in frames.as_chunks::<FRAME>().0 {
            self.frame(f, &mut out);
        }
        out
    }

    /// Avance le temps sans écouter (pause) ; termine la prise en cours.
    pub fn skip(&mut self, n: usize) -> Option<(f64, Vec<f32>)> {
        let t = self.flush();
        self.pos += (self.partial.len() + n) as u64;
        self.partial.clear();
        self.ring.clear();
        self.recent.clear();
        t
    }

    /// Termine la prise en cours (fin du flux).
    pub fn flush(&mut self) -> Option<(f64, Vec<f32>)> {
        self.in_speech = false;
        self.quiet = 0;
        (!self.take.is_empty()).then(|| (self.take_t0, std::mem::take(&mut self.take)))
    }

    fn frame(&mut self, f: &[f32], out: &mut Vec<(f64, Vec<f32>)>) {
        let t = self.pos as f64 / SR;
        self.pos += f.len() as u64;
        let e = crate::audio::rms(f);
        while self.lows.back().is_some_and(|&(_, v)| v >= e) {
            self.lows.pop_back();
        }
        self.lows.push_back((self.nframe, e));
        while self.lows.front().is_some_and(|&(i, _)| i + FLOOR_WIN <= self.nframe) {
            self.lows.pop_front();
        }
        self.nframe += 1;
        let floor = self.lows.front().map(|&(_, v)| v).unwrap_or(0.0);
        let voiced = e > MIN_RMS.max(floor * FLOOR_RATIO);
        self.recent.push_back(voiced);
        if self.recent.len() > 10 {
            self.recent.pop_front();
        }
        if !self.in_speech {
            // début : 5 trames voisées sur les 10 dernières (100 ms sur 200)
            if self.recent.iter().filter(|v| **v).count() >= 5 {
                self.in_speech = true;
                self.quiet = 0;
                self.take_t0 = t - self.ring.len() as f64 / SR;
                self.take = self.ring.drain(..).collect();
                self.take.extend_from_slice(f);
            } else {
                self.ring.extend(f.iter().copied());
                let max = (PREROLL_S * SR) as usize;
                while self.ring.len() > max {
                    self.ring.pop_front();
                }
            }
            return;
        }
        self.take.extend_from_slice(f);
        self.quiet = if voiced { 0 } else { self.quiet + 1 };
        if self.quiet as f64 * FRAME as f64 / SR >= HANG_S {
            self.in_speech = false;
            self.recent.clear();
            out.push((self.take_t0, std::mem::take(&mut self.take)));
        } else if self.take.len() as f64 / SR >= MAX_TAKE_S {
            let cut = crate::record::quiet_cut(&self.take);
            let rest = self.take.split_off(cut);
            out.push((self.take_t0, std::mem::replace(&mut self.take, rest)));
            self.take_t0 += cut as f64 / SR;
        }
    }
}

// ---------------------------------------------------------------------------
// Fenêtres de parole recollée
// ---------------------------------------------------------------------------

/// Morceaux de parole recollés, avec la correspondance vers le temps d'origine.
#[derive(Default)]
pub struct Window {
    pub conv: u64,
    pub audio: Vec<f32>,
    /// (début dans la fenêtre, fin dans la fenêtre, début d'origine), en s
    pieces: Vec<(f64, f64, f64)>,
}

impl Window {
    pub fn len_s(&self) -> f64 {
        self.audio.len() as f64 / SR
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    pub fn add(&mut self, orig_t: f64, samples: &[f32]) {
        if !self.audio.is_empty() {
            self.audio.extend(std::iter::repeat_n(0.0, (PIECE_GAP_S * SR) as usize));
        }
        let ws = self.len_s();
        self.audio.extend_from_slice(samples);
        self.pieces.push((ws, self.len_s(), orig_t));
    }

    /// Temps de la fenêtre -> temps d'origine.
    pub fn map(&self, t: f64) -> f64 {
        let i = self.pieces.partition_point(|p| p.0 <= t).saturating_sub(1);
        match self.pieces.get(i) {
            Some(&(ps, pe, os)) => os + (t - ps).clamp(0.0, pe - ps),
            None => t,
        }
    }
}

// ---------------------------------------------------------------------------
// Transcription
// ---------------------------------------------------------------------------

struct Done {
    conv: u64,
    segments: Vec<Segment>,
    by: String,
}

struct Transcriber {
    cfg: Config,
    dict: Dictionary,
    engine: Option<Engine>,
    last_local: Instant,
}

impl Transcriber {
    fn opts(&self, beam: u32) -> AsrOptions {
        AsrOptions {
            language: Config::language_opt(&self.cfg.general.language),
            prompt: crate::text::dictionary::whisper_prompt(&self.dict, ""),
            threads: self.cfg.threads(),
            vad: false, // déjà triée par Silero sur le Mac
            beam_size: beam,
            drop_annotations: true,
            ..Default::default()
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Window>, tx: mpsc::Sender<Done>, sink: Sink) {
        loop {
            let w = match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(w) => w,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.engine.is_some() && self.last_local.elapsed() > LOCAL_IDLE {
                        self.engine = None;
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let (segments, by) = self.transcribe(&w, &sink);
            let segments = segments
                .into_iter()
                .filter_map(|mut s| {
                    let t = s.text.trim().to_string();
                    if t.is_empty() || is_hallucination(&t, s.no_speech_prob) || is_annotation(&t) {
                        return None;
                    }
                    s.text = format!(
                        " {}",
                        crate::text::dictionary::apply_terms(
                            &t,
                            &self.dict,
                            self.cfg.cleanup.fuzzy_vocabulary,
                            self.cfg.cleanup.fuzzy_threshold
                        )
                    );
                    s.start = w.map(s.start);
                    s.end = w.map(s.end).max(s.start);
                    Some(s)
                })
                .collect();
            if tx.send(Done { conv: w.conv, segments, by }).is_err() {
                return;
            }
        }
    }

    fn transcribe(&mut self, w: &Window, sink: &Sink) -> (Vec<Segment>, String) {
        if self.engine.is_none() {
            match crate::load_engine(&self.cfg, None) {
                Ok(e) => self.engine = Some(e),
                Err(e) => {
                    sink(Event::Warning(format!("modèle local indisponible : {e:#}")));
                    return (vec![], String::new());
                }
            }
        }
        self.last_local = Instant::now();
        let e = self.engine.as_ref().unwrap();
        match e.transcribe(&w.audio, &self.opts(5), Default::default()) {
            Ok(o) => (o.segments, e.model_name.clone()),
            Err(err) => {
                sink(Event::Warning(format!("transcription locale : {err:#}")));
                (vec![], String::new())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Boucle d'écoute
// ---------------------------------------------------------------------------

struct Conv {
    id: u64,
    t0: f64,
    last_speech: f64,
    pending: usize,
    closed: bool,
    segments: Vec<Segment>,
    by: Vec<String>,
}

enum Source {
    Mic(Recorder, Resampler),
    File { samples: Vec<f32>, pos: usize, realtime: bool },
}

fn run_loop(
    cfg: &Config,
    args: &ListenArgs,
    stop: &AtomicBool,
    paused: &AtomicBool,
    busy: &AtomicBool,
    sink: &Sink,
) -> Result<()> {
    let lc = &cfg.listen;
    let gap_s = args.gap.unwrap_or(lc.gap_minutes).max(0.05) * 60.0;
    let max_s = lc.max_minutes.max(1) as f64 * 60.0;
    let backend = format!("ce Mac ({})", cfg.general.model);

    let (mut source, device) = match &args.file {
        Some(f) => {
            let d = crate::audio::decode::decode_file(f, false)?;
            (Source::File { samples: d.mono(), pos: 0, realtime: args.realtime }, format!("fichier {}", f.display()))
        }
        None => {
            let hint = pick_device(args.mic.as_deref().unwrap_or(&lc.input_device));
            let rec = Recorder::start(&hint).context("micro de l'écoute continue")?;
            let rs = Resampler::new(rec.rate, SAMPLE_RATE);
            let name = rec.device.clone();
            (Source::Mic(rec, rs), name)
        }
    };
    let mut vad = match Vad::load() {
        Ok(v) => v,
        Err(e) => {
            sink(Event::Warning(format!("VAD indisponible ({e:#}) : seuil d'énergie seul")));
            None
        }
    };
    if vad.is_none() {
        sink(Event::Warning(format!(
            "modèle VAD absent : `vocscript models download {}` (sinon bruits et télé passent plus souvent)",
            crate::asr::models::VAD_MODEL
        )));
    }
    sink(Event::Started { device: device.clone(), backend });

    let dict = Dictionary::load().unwrap_or_default();
    let (win_tx, win_rx) = mpsc::channel::<Window>();
    let (done_tx, done_rx) = mpsc::channel::<Done>();
    {
        let t = Transcriber { cfg: cfg.clone(), dict: dict.clone(), engine: None, last_local: Instant::now() };
        let s = sink.clone();
        std::thread::Builder::new().name("listen-asr".into()).spawn(move || t.run(win_rx, done_tx, s))?;
    }

    let start_wall = Local::now();
    let at = |t: f64| start_wall + chrono::Duration::milliseconds((t * 1000.0) as i64);
    let mut gate = Gate::new();
    let mut convs: Vec<Conv> = Vec::new();
    let mut next_id = 0u64;
    let mut window = Window::default();
    let mut deposits: Vec<std::thread::JoinHandle<()>> = Vec::new();
    let send = |w: &mut Window, convs: &mut Vec<Conv>| {
        if w.is_empty() {
            return;
        }
        let w = std::mem::take(w);
        if let Some(c) = convs.iter_mut().find(|c| c.id == w.conv) {
            c.pending += 1;
        }
        let _ = win_tx.send(w);
    };

    loop {
        let mut ended = stop.load(Ordering::SeqCst);
        // 1. audio
        let chunk: Vec<f32> = match &mut source {
            Source::Mic(rec, rs) => {
                std::thread::sleep(Duration::from_millis(100));
                let mut out = Vec::new();
                rs.push(&rec.drain(), &mut out);
                out
            }
            Source::File { samples, pos, realtime } => {
                let step = if *realtime { SAMPLE_RATE as usize / 10 } else { SAMPLE_RATE as usize * 2 };
                if *realtime {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let end = (*pos + step).min(samples.len());
                let c = samples[*pos..end].to_vec();
                *pos = end;
                if *pos >= samples.len() {
                    ended = true;
                }
                c
            }
        };
        // Mac en veille : le micro ne livre rien mais l'horloge avance. On avance le temps de
        // l'écoute d'autant (la prise en cours se termine, la conversation se clôt après le
        // silence) pour que les heures des conversations restent justes.
        let mut takes: Vec<(f64, Vec<f32>)> = Vec::new();
        if matches!(source, Source::Mic(..)) {
            let behind = (Local::now() - at(gate.now())).num_milliseconds() as f64 / 1000.0 - chunk.len() as f64 / SR;
            if behind > CLOCK_JUMP_S {
                takes.extend(gate.skip((behind * SR) as usize));
            }
        }
        if paused.load(Ordering::SeqCst) {
            takes.extend(gate.skip(chunk.len()));
        } else {
            takes.extend(gate.push(&chunk));
        }
        if ended {
            takes.extend(gate.flush());
        }
        // 2. prises -> parole (Silero) -> fenêtres
        for (t0, samples) in takes {
            let regions = match vad.as_mut() {
                Some(v) => v.regions(&samples).unwrap_or_else(|_| vec![(0, samples.len())]),
                None => vec![(0, samples.len())],
            };
            let speech: usize = regions.iter().map(|(a, b)| b - a).sum();
            if (speech as f64) / SR < MIN_SPEECH_S {
                continue;
            }
            let first = t0 + regions[0].0 as f64 / SR;
            let last = t0 + regions[regions.len() - 1].1 as f64 / SR;
            let open = convs.iter().any(|c| !c.closed);
            if !open {
                next_id += 1;
                convs.push(Conv {
                    id: next_id,
                    t0: first,
                    last_speech: last,
                    pending: 0,
                    closed: false,
                    segments: vec![],
                    by: vec![],
                });
            }
            let conv_id = convs.iter().rev().find(|c| !c.closed).map(|c| c.id).unwrap_or(next_id);
            if window.conv != conv_id {
                send(&mut window, &mut convs);
                window.conv = conv_id;
            }
            for (a, b) in regions {
                let piece = &samples[a..b];
                if !window.is_empty() && window.len_s() + PIECE_GAP_S + piece.len() as f64 / SR > WINDOW_S {
                    send(&mut window, &mut convs);
                    window.conv = conv_id;
                }
                window.add(t0 + a as f64 / SR, piece);
            }
            if let Some(c) = convs.iter_mut().find(|c| c.id == conv_id) {
                c.last_speech = c.last_speech.max(last);
            }
        }
        // 3. fenêtre partielle après un silence, fin de conversation
        let now = gate.now();
        let idle = |last: f64| if gate.speaking() { 0.0 } else { now - last };
        if let Some((id, last)) = convs.iter().rev().find(|c| !c.closed).map(|c| (c.id, c.last_speech))
            && !window.is_empty()
            && window.conv == id
            && (idle(last) >= FLUSH_IDLE_S || ended)
        {
            send(&mut window, &mut convs);
        }
        for i in 0..convs.len() {
            let (id, closed, t0, last) = (convs[i].id, convs[i].closed, convs[i].t0, convs[i].last_speech);
            if !closed && (ended || idle(last) >= gap_s || last - t0 >= max_s) {
                if window.conv == id {
                    send(&mut window, &mut convs);
                }
                convs[i].closed = true;
            }
        }
        // 4. résultats
        let got = |d: Done, convs: &mut Vec<Conv>| {
            if let Some(c) = convs.iter_mut().find(|c| c.id == d.conv) {
                c.pending = c.pending.saturating_sub(1);
                if !d.by.is_empty() && !c.by.contains(&d.by) {
                    c.by.push(d.by.clone());
                }
                for s in &d.segments {
                    sink(Event::Text { at: at(s.start), text: s.text.clone() });
                }
                c.segments.extend(d.segments);
            }
        };
        while let Ok(d) = done_rx.try_recv() {
            got(d, &mut convs);
        }
        // 5. conversations closes et transcrites : dépôt (dans un thread : l'écoute continue)
        let mut i = 0;
        while i < convs.len() {
            if convs[i].closed && convs[i].pending == 0 {
                let c = convs.remove(i);
                let (cfg2, dict2, sink2, dev) = (cfg.clone(), dict.clone(), sink.clone(), device.clone());
                let started = at(c.t0);
                let dry = args.dry_run;
                deposits.push(std::thread::spawn(move || deposit(&cfg2, &dict2, c, started, &dev, dry, &sink2)));
            } else {
                i += 1;
            }
        }
        // 6. conversation pas encore déposée : une conversation sort de `convs` dès que son dépôt
        // commence, alors que ce dépôt (compte rendu) est l'étape lente ; il compte donc aussi.
        deposits.retain(|d| !d.is_finished());
        busy.store(
            gate.speaking() || !window.is_empty() || !convs.is_empty() || !deposits.is_empty(),
            Ordering::SeqCst,
        );
        if ended {
            if convs.is_empty() {
                break;
            }
            // attente des dernières transcriptions
            if let Ok(d) = done_rx.recv_timeout(Duration::from_millis(500)) {
                got(d, &mut convs);
            }
        }
    }
    for d in deposits {
        let _ = d.join();
    }
    Ok(())
}

fn deposit(
    cfg: &Config,
    dict: &Dictionary,
    mut c: Conv,
    started: DateTime<Local>,
    device: &str,
    dry: bool,
    sink: &Sink,
) {
    c.segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    let words: usize = c.segments.iter().map(|s| s.text.split_whitespace().count()).sum();
    let duration_s = (c.last_speech - c.t0).max(0.0);
    if words < cfg.listen.min_words.max(1) {
        sink(Event::Skipped { duration_s, words });
        return;
    }
    for s in &mut c.segments {
        s.start -= c.t0;
        s.end -= c.t0;
    }
    let mut t = Transcript {
        id: None,
        title: String::new(),
        source: "écoute continue".into(),
        language: cfg.general.language.clone(),
        duration_s,
        model: if c.by.is_empty() { "?".into() } else { c.by.join(" + ") },
        created_at: crate::store::now(),
        processing_s: 0.0,
        segments: c.segments,
        summary: None,
    };
    let (mut subject, notes) = crate::text::topic::summarize_and_subject(cfg, &mut t, dict, &cfg.listen.summary);
    for n in notes.into_iter().filter(|n| !n.starts_with("compte rendu : activez")) {
        sink(Event::Warning(n));
    }
    subject.source = Some(format!("écoute continue · {device}"));
    t.title = subject.title.clone();
    if dry {
        sink(Event::Deposited { title: t.title, duration_s, words, path: None });
        return;
    }
    if cfg.history.enabled {
        match crate::store::Store::open().and_then(|s| s.insert_transcript(&t)) {
            Ok(id) => t.id = Some(id),
            Err(e) => sink(Event::Warning(format!("historique : {e:#}"))),
        }
    }
    let path = match crate::depot::write(cfg, &t, &subject, &started, None, None) {
        Ok(p) => p,
        Err(e) => {
            sink(Event::Warning(format!("dépôt : {e:#}")));
            None
        }
    };
    sink(Event::Deposited { title: t.title, duration_s, words, path });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// « Parole » : syllabes de 250 ms séparées de 100 ms de quasi-silence.
    fn tone(secs: f64, amp: f32) -> Vec<f32> {
        (0..(secs * SR) as usize)
            .map(|i| {
                let in_syl = (i % 5600) < 4000;
                if in_syl { amp * ((i as f32) * 0.07).sin() } else { 0.0003 * ((i as f32) * 0.9).sin() }
            })
            .collect()
    }

    fn noise(secs: f64, amp: f32) -> Vec<f32> {
        let mut x = 12345u32;
        (0..(secs * SR) as usize)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                amp * ((x >> 8) as f32 / (1u32 << 24) as f32 - 0.5)
            })
            .collect()
    }

    #[test]
    fn gate_finds_takes_and_their_times() {
        let mut g = Gate::new();
        let mut all = Vec::new();
        let mut stream = noise(3.0, 0.002);
        stream.extend(tone(2.0, 0.1)); // 3,0 → 5,0
        stream.extend(noise(4.0, 0.002));
        stream.extend(tone(1.0, 0.1)); // 9,0 → 10,0
        stream.extend(noise(3.0, 0.002));
        for c in stream.chunks(1600) {
            all.extend(g.push(c));
        }
        all.extend(g.flush());
        assert_eq!(all.len(), 2, "{:?}", all.iter().map(|(t, s)| (*t, s.len())).collect::<Vec<_>>());
        // pré-roulage de 0,5 s, fin 1 s après la parole
        assert!((all[0].0 - 2.5).abs() < 0.1, "{}", all[0].0);
        assert!((all[0].1.len() as f64 / SR - 3.5).abs() < 0.2, "{}", all[0].1.len() as f64 / SR);
        assert!((all[1].0 - 8.5).abs() < 0.1, "{}", all[1].0);
        assert!((g.now() - 13.0).abs() < 0.01);
    }

    #[test]
    fn gate_ignores_steady_noise_and_cuts_long_takes() {
        let mut g = Gate::new();
        let mut n = 0;
        // ventilateur : bruit fort mais constant -> le seuil monte, aucune prise après l'adaptation
        let fan = noise(120.0, 0.03);
        for c in fan.chunks(1600) {
            n += g.push(c).len();
        }
        let late: usize = noise(20.0, 0.03).chunks(1600).map(|c| g.push(c).len()).sum();
        assert_eq!(late, 0, "prises sur un bruit constant (avant adaptation : {n})");
        // parole continue de 70 s : découpée en prises de 28 s au plus
        let mut g = Gate::new();
        let mut takes = Vec::new();
        for c in tone(70.0, 0.1).chunks(1600) {
            takes.extend(g.push(c));
        }
        takes.extend(g.flush());
        assert!(takes.len() >= 3, "{}", takes.len());
        assert!(takes.iter().all(|(_, s)| s.len() as f64 / SR <= MAX_TAKE_S + 0.1));
        let total: usize = takes.iter().map(|(_, s)| s.len()).sum();
        assert_eq!(total, (70.0 * SR) as usize);
        for w in takes.windows(2) {
            assert!((w[0].0 + w[0].1.len() as f64 / SR - w[1].0).abs() < 1e-6);
        }
    }

    #[test]
    fn pause_advances_time_and_closes_take() {
        let mut g = Gate::new();
        let t = g.push(&tone(2.0, 0.1));
        assert!(t.is_empty());
        let closed = g.skip(SAMPLE_RATE as usize * 5);
        assert!(closed.is_some());
        assert!((g.now() - 7.0).abs() < 0.01);
    }

    #[test]
    fn window_maps_back_to_original_time() {
        let mut w = Window::default();
        w.add(100.0, &vec![0.0; SAMPLE_RATE as usize * 2]); // fenêtre 0-2 -> 100-102
        w.add(250.0, &vec![0.0; SAMPLE_RATE as usize * 3]); // fenêtre 2,3-5,3 -> 250-253
        assert!((w.len_s() - 5.3).abs() < 1e-9);
        assert!((w.map(1.0) - 101.0).abs() < 1e-9);
        assert!((w.map(2.15) - 102.0).abs() < 1e-9); // dans le blanc : fin du morceau précédent
        assert!((w.map(3.3) - 251.0).abs() < 1e-9);
        assert!((w.map(9.0) - 253.0).abs() < 1e-9);
    }
}
