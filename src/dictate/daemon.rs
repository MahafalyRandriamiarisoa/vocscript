//! Démon de dictée : boucle d'événements (barre des menus, raccourcis, touche Fn, fenêtres),
//! thread audio (capture micro) et thread de reconnaissance (Whisper, post-traitement, insertion).
//!
//! Déclencheurs :
//! - touche Fn (façon Willow Voice) : maintenir = push-to-talk ; double appui = mains libres,
//!   un nouvel appui termine ; Échap annule ;
//! - Fn+Espace (façon bouton d'enregistrement de ChatGPT) : mode Enregistrement — panneau flottant, transcription
//!   en direct, pause, puis transcription complète, compte rendu, historique et exports ;
//! - raccourci classique optionnel (aucun par défaut) et raccourci du mode commande.

use super::context::{AppContext, frontmost_app, notify, play};
use super::fnkey::{Act, FnKey};
use super::keytap::{self, KeyEvent, TriggerKey};
use super::mainwin::{AppMenu, MainWindow};
use super::trayicon::{self, Glyph};
use super::ui::{Hud, RecPanel};
use super::{DictateArgs, accessibility_trusted, dictation_model, insert, save_take, transcribe_take_with};
use crate::asr::whisper::{Engine, Hooks};
use crate::asr::{AsrOptions, models};
use crate::audio::capture::{MicProbe, Recorder};
use crate::audio::resample::Resampler;
use crate::audio::{DIGITAL_SILENCE, SAMPLE_RATE, WavStream};
use crate::config::{Config, Dictionary};
use crate::listen::Event as ListenEvent;
use crate::{export, pipeline, store, text};
use anyhow::{Context, Result, bail};
use global_hotkey::hotkey::{Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{TrayIcon, TrayIconBuilder};

/// Rafraîchissement du vu-mètre.
const METER_TICK: Duration = Duration::from_millis(50);
/// Taille des blocs transcrits en direct pendant un enregistrement.
const LIVE_CHUNK_S: usize = 8;
/// Vérification de l'Accessibilité tant qu'elle manque.
const AX_POLL: Duration = Duration::from_secs(3);
/// Code de sortie « relancez-moi » : l'agent de connexion (KeepAlive SuccessfulExit = false) relance.
const EXIT_RESTART: i32 = 75;
/// Rafraîchissement de l'état montré dans la fenêtre principale (autorisations).
const MAIN_POLL: Duration = Duration::from_millis(1500);
/// Vérification de santé : écoute du clavier encore active, saisie sécurisée, boucle en retard.
const HEALTH_TICK: Duration = Duration::from_secs(2);
/// Retard de la boucle principale au-delà duquel il est noté dans le journal.
const LOOP_LAG_LOG: Duration = Duration::from_millis(1500);
/// Prise sans aucun signal depuis ce délai : le micro est annoncé comme muet dans la bulle (un
/// casque Bluetooth ne livre que des zéros pendant ~0,7 s à l'ouverture).
const MIC_SILENT_AFTER: Duration = Duration::from_millis(1500);
/// Micro toujours pas ouvert après ce délai : la bulle dit « Ouverture du micro… » (sous ce
/// délai, l'ouverture d'un casque Bluetooth, ~0,4 s, ne fait pas clignoter la bulle).
const MIC_OPENING_AFTER: Duration = Duration::from_millis(600);
/// Fin d'une dictée annoncée avant sa durée maximale : sans cela, la prise s'arrêtait en silence
/// et la suite était dictée dans le vide (09/12 : 50 s et 88 s perdues après deux coupures à
/// 10 min). Pendant la fenêtre d'alerte (un quart de la limite, de 30 s à 2 min), la bulle prend
/// un liseré et une jauge orange qui se vide, avec le temps restant ; dans les 30 dernières
/// secondes, tout passe au rouge et la bulle compte les secondes. Un son à chaque étape.
const LIMIT_WARN_BEFORE: Duration = Duration::from_secs(30);
const LIMIT_WINDOW_MAX: Duration = Duration::from_secs(120);
/// Second Fn+Espace dans ce délai après la fin d'un enregistrement : double appui (ou Mac lent),
/// pas une demande de nouvel enregistrement.
const REC_RESTART_GUARD: Duration = Duration::from_millis(1000);
/// Ouverture du micro plus longue que cela : notée dans le journal.
const MIC_OPEN_LOG: Duration = Duration::from_millis(300);
/// Maintien plus court que cela : la prise est trop brève pour contenir une dictée.
const SHORT_HOLD_MS: u64 = 600;
/// Nouvel appui dans ce délai après un appui resté sans effet : sans doute un double appui trop lent.
const MISSED_TAP_WINDOW: Duration = Duration::from_millis(1500);

/// SIGUSR1 reçu : démarrer ou terminer un enregistrement (automatisation, scripts, Raccourcis).
static RECORD_SIGNAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_sigusr1(_: libc::c_int) {
    RECORD_SIGNAL.store(true, Ordering::SeqCst); // seule opération sûre dans un gestionnaire de signal
}

/// SIGTERM reçu : quitter comme « Quitter vocscript » (la conversation écoutée est déposée).
static QUIT_SIGNAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_sigterm(_: libc::c_int) {
    QUIT_SIGNAL.store(true, Ordering::SeqCst);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Dictation,
    Command,
}

struct Job {
    samples: Vec<f32>,
    rate: u32,
    kind: Kind,
    app: AppContext,
    released_at: Instant,
    /// Micro de la prise (pour expliquer une prise ignorée).
    device: String,
    /// Durée de la prise à l'horloge (début → relâchement), à comparer à l'audio reçu.
    wall_ms: u64,
}

/// Travail du thread de reconnaissance.
enum Work {
    /// Prise de dictée ou de commande (prioritaire).
    Take(Job),
    /// Bloc d'enregistrement à transcrire en direct (16 kHz, `offset` en s).
    RecChunk { session: u64, offset: f64, samples16: Vec<f32> },
    /// Fin d'enregistrement : transcription complète du fichier.
    RecFinal { session: u64, path: PathBuf, stereo: bool, started: chrono::DateTime<chrono::Local> },
}

impl Work {
    fn priority(&self) -> u8 {
        match self {
            Work::Take(_) => 0,
            Work::RecFinal { .. } => 1,
            Work::RecChunk { .. } => 2,
        }
    }
}

enum AudioCmd {
    Start(Kind, AppContext),
    Stop(Instant),
    Cancel,
    RecStart(u64),
    RecPause(bool),
    RecStop,
    RecCancel,
    Quit,
}

#[derive(Debug, Clone, serde::Serialize)]
struct RecResult {
    title: String,
    summary: Option<String>,
    text: String,
    note: String,
    duration: f64,
    /// Transcription déposée dans le dépôt (`~/…/2026-11-08_14h32_sujet.txt`), vide sinon.
    file: String,
    #[serde(skip)]
    dir: PathBuf,
    #[serde(skip)]
    html: Option<PathBuf>,
    #[serde(skip)]
    txt: Option<PathBuf>,
    /// Entrée d'historique (pour la suppression).
    #[serde(skip)]
    id: Option<i64>,
}

#[derive(Debug)]
enum UserEvent {
    Hotkey(GlobalHotKeyEvent),
    Menu(MenuEvent),
    Key(KeyEvent),
    Ui(String),
    /// Message de la page de la fenêtre principale (JSON).
    MainUi(String),
    EngineReady(String),
    /// Aucun modèle installé : la dictée attend que l'utilisateur en télécharge un (fenêtre).
    SetupNeeded,
    /// Correction apprise après une dictée (« Appris : kubernetis → Kubernetes »).
    Learned(String),
    Busy(bool),
    Done(String),
    /// Prise ignorée, avec un motif à montrer dans la bulle (« Aucun son reçu de … »).
    Dropped(String),
    /// Essai caché (VOCSCRIPT_TEST_TAKE_MS) : début (`true`) ou fin d'une prise de dictée.
    TestTake(bool),
    Error(String),
    /// Capture arrêtée par le thread audio : durée maximale atteinte, la prise part en transcription.
    AutoStopped,
    /// Le micro n'a pas pu être ouvert pour une prise (motif).
    MicFailed(String),
    RecStarted {
        session: u64,
        warning: Option<String>,
    },
    /// Le micro d'un enregistrement ne livre plus rien (`silent` : motif) ou livre de nouveau du
    /// son (`None`). `from_start` : rien n'a encore été capté depuis le début de l'enregistrement.
    RecMic {
        session: u64,
        silent: Option<String>,
        from_start: bool,
    },
    /// Le moteur de reconnaissance n'a pas pu être chargé : aucune dictée possible.
    EngineFailed(String),
    RecLive {
        session: u64,
        items: Vec<(f64, String)>,
    },
    RecProgress {
        session: u64,
        pct: i32,
    },
    /// Enregistrement arrêté par le thread audio (durée maximale atteinte).
    RecAutoStopped {
        session: u64,
    },
    /// SIGUSR1 : bascule du mode Enregistrement.
    RecordToggle,
    /// SIGTERM : arrêt propre.
    Quit,
    RecDone {
        session: u64,
        result: RecResult,
    },
    /// `dir` : dossier daté de l'enregistrement, à effacer si la session a été supprimée entre-temps.
    RecError {
        session: u64,
        msg: String,
        dir: Option<PathBuf>,
    },
    /// Écoute continue (texte jamais journalisé).
    Listen(ListenEvent),
    /// Recherche automatique des mises à jour : dernière version publiée, ou motif de l'échec.
    UpdateChecked(Result<String, String>),
}

// ---------------------------------------------------------------------------
// Thread audio
// ---------------------------------------------------------------------------

struct Active {
    rec: Option<Recorder>,
    kind: Kind,
    app: AppContext,
    started: Instant,
}

fn source<'a>(a: &'a Active, persistent: &'a Option<Recorder>) -> Option<&'a Recorder> {
    a.rec.as_ref().or(persistent.as_ref())
}

/// Enregistrement long en cours : écrit au fil de l'eau (16 kHz, mono ou stéréo micro/système).
struct RecSession {
    session: u64,
    mic: Recorder,
    sys: Option<Recorder>,
    wav: WavStream,
    path: PathBuf,
    rs_mic: Resampler,
    rs_sys: Option<Resampler>,
    q_mic: Vec<f32>,
    q_sys: Vec<f32>,
    live: bool,
    live_buf: Vec<f32>,
    live_t0: f64,
    paused: bool,
    started: chrono::DateTime<chrono::Local>,
    /// Levé après l'envoi d'un bloc en direct : la transcription d'un enregistrement précédent
    /// cède la main entre deux fenêtres pour l'afficher.
    wake: Arc<AtomicBool>,
    /// Silence en cours sur le micro : durée, échantillons reçus pendant ce silence.
    quiet: Duration,
    quiet_frames: usize,
    pumped_at: Instant,
    /// Du son a déjà été capté pendant cet enregistrement.
    heard: bool,
    /// Micro signalé à l'interface comme ne livrant rien.
    flagged: bool,
}

/// Silence continu au-delà duquel le micro d'un enregistrement est signalé (les zéros de mise en
/// route d'un casque Bluetooth durent moins d'une seconde).
const REC_QUIET: Duration = Duration::from_secs(3);

/// Motif affiché quand un micro ne livre rien.
fn mic_silent_message(device: &str, muted: bool, no_samples: bool) -> String {
    let dev = crate::truncate(if device.is_empty() { "micro" } else { device }, 26);
    if muted {
        format!("Micro « {dev} » coupé (muet) : réactivez-le")
    } else if no_samples {
        format!("Aucun son reçu de « {dev} » — micro débranché ?")
    } else {
        format!("« {dev} » n'envoie que du silence — micro coupé ?")
    }
}

/// Comme [`mic_silent_message`], mais dit d'abord si macOS refuse le micro à vocscript : un
/// accès refusé donne aussi un flux de silence, qu'on prenait pour un micro débranché.
fn mic_problem_message(device: &str, muted: bool, no_samples: bool) -> String {
    match super::system::mic_status() {
        "denied" | "restricted" => "Accès au micro refusé : ouvrez vocscript > Autorisations".to_string(),
        _ => mic_silent_message(device, muted, no_samples),
    }
}

impl RecSession {
    fn open(
        cfg: &Config,
        session: u64,
        level: &Arc<AtomicU32>,
        wake: &Arc<AtomicBool>,
    ) -> Result<(Self, Option<String>)> {
        let started = chrono::Local::now();
        let dir = cfg.recorder.dir().join(started.format("%Y-%m-%d_%Hh%M%S").to_string());
        let path = dir.join("enregistrement.wav");
        let mic = Recorder::start_with_level(&cfg.dictation.input_device, level.clone())?;
        let mut warning = None;
        let sys = if cfg.recorder.system_audio.trim().is_empty() {
            None
        } else {
            match Recorder::start(&cfg.recorder.system_audio) {
                Ok(r) => Some(r),
                Err(e) => {
                    warning = Some(format!("audio système indisponible ({e:#}) : micro seul"));
                    None
                }
            }
        };
        let channels = if sys.is_some() { 2 } else { 1 };
        let wav = WavStream::create(&path, channels, SAMPLE_RATE)?;
        Ok((
            Self {
                session,
                rs_mic: Resampler::new(mic.rate, SAMPLE_RATE),
                rs_sys: sys.as_ref().map(|s| Resampler::new(s.rate, SAMPLE_RATE)),
                mic,
                sys,
                wav,
                path,
                q_mic: Vec::new(),
                q_sys: Vec::new(),
                live: cfg.recorder.live,
                live_buf: Vec::new(),
                live_t0: 0.0,
                paused: false,
                started,
                wake: wake.clone(),
                quiet: Duration::ZERO,
                quiet_frames: 0,
                pumped_at: Instant::now(),
                heard: false,
                flagged: false,
            },
            warning,
        ))
    }

    /// Changement d'état du micro à signaler : `Some(Some(motif))` il ne livre plus rien,
    /// `Some(None)` le son est revenu. Un micro déjà coupé à l'ouverture est signalé tout de suite.
    fn mic_change(&mut self) -> Option<Option<String>> {
        if self.paused {
            return None;
        }
        let muted = !self.heard && self.mic.probe.muted();
        let silent = muted || self.quiet >= REC_QUIET;
        if silent == self.flagged {
            return None;
        }
        self.flagged = silent;
        Some(silent.then(|| mic_problem_message(&self.mic.device, muted, self.quiet_frames == 0)))
    }

    fn seconds(&self) -> f64 {
        self.wav.frames as f64 / SAMPLE_RATE as f64
    }

    /// Récupère l'audio capturé, l'écrit et découpe les blocs de transcription en direct.
    fn pump(&mut self, work: &Sender<Work>) -> Result<()> {
        let m = self.mic.drain();
        let s = self.sys.as_ref().map(|r| r.drain());
        let since = self.pumped_at.elapsed();
        self.pumped_at = Instant::now();
        if self.paused {
            self.quiet = Duration::ZERO;
            self.quiet_frames = 0;
            return Ok(());
        }
        // Zéros exacts ou aucun échantillon : le micro ne livre rien (une pièce silencieuse a
        // toujours un bruit de fond).
        if m.iter().any(|v| v.abs() >= DIGITAL_SILENCE) {
            self.quiet = Duration::ZERO;
            self.quiet_frames = 0;
            self.heard = true;
        } else {
            self.quiet += since;
            self.quiet_frames += m.len();
        }
        self.rs_mic.push(&m, &mut self.q_mic);
        if let (Some(s), Some(r)) = (s, self.rs_sys.as_mut()) {
            r.push(&s, &mut self.q_sys);
        }
        let stereo = self.sys.is_some();
        let n = if stereo { self.q_mic.len().min(self.q_sys.len()) } else { self.q_mic.len() };
        if n == 0 {
            return Ok(());
        }
        let mixed: Vec<f32> = if stereo {
            let mut inter = Vec::with_capacity(n * 2);
            for i in 0..n {
                inter.push(self.q_mic[i]);
                inter.push(self.q_sys[i]);
            }
            self.wav.write_interleaved(&inter, 2)?;
            let m = (0..n).map(|i| (self.q_mic[i] + self.q_sys[i]) * 0.5).collect();
            self.q_sys.drain(..n);
            m
        } else {
            self.wav.write_interleaved(&self.q_mic[..n], 1)?;
            self.q_mic[..n].to_vec()
        };
        self.q_mic.drain(..n);
        if self.live {
            self.live_buf.extend_from_slice(&mixed);
            if self.live_buf.len() >= SAMPLE_RATE as usize * LIVE_CHUNK_S {
                let cut = crate::record::quiet_cut(&self.live_buf);
                let rest = self.live_buf.split_off(cut);
                let chunk = std::mem::replace(&mut self.live_buf, rest);
                let len = chunk.len() as f64 / SAMPLE_RATE as f64;
                let _ = work.send(Work::RecChunk { session: self.session, offset: self.live_t0, samples16: chunk });
                self.wake.store(true, Ordering::SeqCst);
                self.live_t0 += len;
            }
        }
        Ok(())
    }

    fn finish(mut self, work: &Sender<Work>) -> Result<()> {
        self.paused = false;
        self.pump(work)?;
        let stereo = self.sys.is_some();
        let Self { wav, path, session, started, mic, sys, .. } = self;
        drop(mic);
        drop(sys);
        wav.finalize()?;
        let _ = work.send(Work::RecFinal { session, path, stereo, started });
        Ok(())
    }

    fn discard(self) {
        let Self { wav, path, mic, sys, .. } = self;
        drop(mic);
        drop(sys);
        let _ = wav.finalize();
        let _ = std::fs::remove_file(&path);
        if let Some(d) = path.parent() {
            let _ = std::fs::remove_dir(d); // seulement s'il est vide
        }
    }
}

fn audio_thread(
    cfg: Config,
    rx: Receiver<AudioCmd>,
    work: Sender<Work>,
    proxy: EventLoopProxy<UserEvent>,
    level: Arc<AtomicU32>,
    rec_level: Arc<AtomicU32>,
    take_pending: Arc<AtomicBool>,
    mic: Arc<MicProbe>,
) {
    let open = || Recorder::start_probed(&cfg.dictation.input_device, level.clone(), mic.clone());
    let mut persistent: Option<Recorder> = None;
    if cfg.dictation.keep_mic_open {
        match open() {
            Ok(r) => persistent = Some(r),
            Err(e) => {
                let _ = proxy.send_event(UserEvent::Error(format!("micro : {e:#}")));
            }
        }
    }
    let mut active: Option<Active> = None;
    let mut rec: Option<RecSession> = None;
    let max = Duration::from_secs(cfg.dictation.max_duration_s.max(5));
    let rec_max = cfg.recorder.max_minutes.max(1) as f64 * 60.0;
    let finish = |a: Active, released_at: Instant, persistent: &Option<Recorder>| {
        let (samples, rate, device) = match source(&a, persistent) {
            Some(r) => (r.drain(), r.rate, r.device.clone()),
            None => (vec![], SAMPLE_RATE, String::new()),
        };
        level.store(0, Ordering::Relaxed);
        let wall_ms = released_at.saturating_duration_since(a.started).as_millis() as u64;
        let Active { rec, kind, app, .. } = a;
        drop(rec);
        let _ = work.send(Work::Take(Job { samples, rate, kind, app, released_at, device, wall_ms }));
        // levé après l'envoi : une fin d'enregistrement en cours cède la main entre deux fenêtres
        take_pending.store(true, Ordering::SeqCst);
    };
    let rec_fail = |session: u64, e: anyhow::Error| {
        rec_level.store(0, Ordering::Relaxed);
        let _ = proxy.send_event(UserEvent::RecError { session, msg: format!("{e:#}"), dir: None });
    };
    loop {
        let timeout = if rec.is_some() { 150 } else { 250 };
        match rx.recv_timeout(Duration::from_millis(timeout)) {
            Ok(AudioCmd::Start(kind, app)) => {
                drop(active.take()); // une nouvelle prise remplace une prise non terminée
                let r = if let Some(p) = &persistent {
                    p.clear();
                    mic.begin(&p.device, p.muted_now(&cfg.dictation.input_device));
                    mic.mark_open(); // micro gardé ouvert : le flux tourne déjà
                    None
                } else {
                    let t0 = Instant::now();
                    match open() {
                        Ok(r) => {
                            // Ce qui est dit pendant l'ouverture du micro n'est pas capté : une
                            // ouverture lente (casque Bluetooth qui passe en mode appel) mange le
                            // début de la prise. Le journal en garde la mesure.
                            let took = t0.elapsed();
                            if took >= MIC_OPEN_LOG {
                                eprintln!(
                                    "micro : « {} » ouvert en {} ms (le début de la prise n'est pas capté)",
                                    r.device,
                                    took.as_millis()
                                );
                            }
                            Some(r)
                        }
                        Err(e) => {
                            let _ = proxy.send_event(UserEvent::MicFailed(format!("{e:#}")));
                            continue;
                        }
                    }
                };
                active = Some(Active { rec: r, kind, app, started: Instant::now() });
            }
            Ok(AudioCmd::Stop(released_at)) => {
                if let Some(a) = active.take() {
                    finish(a, released_at, &persistent);
                }
            }
            Ok(AudioCmd::Cancel) => {
                if active.take().is_some() {
                    if let Some(p) = &persistent {
                        p.clear();
                    }
                    level.store(0, Ordering::Relaxed);
                }
            }
            Ok(AudioCmd::RecStart(session)) => {
                if let Some(old) = rec.take() {
                    old.discard();
                }
                match RecSession::open(&cfg, session, &rec_level, &take_pending) {
                    Ok((r, warning)) => {
                        eprintln!("enregistrement démarré : {}", r.path.display());
                        rec = Some(r);
                        let _ = proxy.send_event(UserEvent::RecStarted { session, warning });
                    }
                    Err(e) => rec_fail(session, e),
                }
            }
            Ok(AudioCmd::RecPause(p)) => {
                if let Some(r) = rec.as_mut() {
                    if !p {
                        let _ = r.mic.drain(); // rien de ce qui a été dit pendant la pause
                        if let Some(s) = &r.sys {
                            let _ = s.drain();
                        }
                    }
                    r.paused = p;
                    rec_level.store(0, Ordering::Relaxed);
                }
            }
            Ok(AudioCmd::RecStop) => {
                if let Some(r) = rec.take() {
                    let session = r.session;
                    rec_level.store(0, Ordering::Relaxed);
                    if let Err(e) = r.finish(&work) {
                        rec_fail(session, e);
                    }
                }
            }
            Ok(AudioCmd::RecCancel) => {
                if let Some(r) = rec.take() {
                    r.discard();
                    rec_level.store(0, Ordering::Relaxed);
                }
            }
            Ok(AudioCmd::Quit) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(r) = rec.take() {
                    let _ = r.finish(&work); // l'audio est conservé même si l'on quitte
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if active.as_ref().is_some_and(|a| a.started.elapsed() > max) {
                    let a = active.take().unwrap();
                    finish(a, Instant::now(), &persistent);
                    let _ = proxy.send_event(UserEvent::AutoStopped);
                }
            }
        }
        if let Some(r) = rec.as_mut() {
            let session = r.session;
            if let Err(e) = r.pump(&work) {
                let r = rec.take().unwrap();
                r.discard();
                rec_fail(session, e);
            } else if let Some(silent) = r.mic_change() {
                let _ = proxy.send_event(UserEvent::RecMic { session, silent, from_start: !r.heard });
            } else if r.seconds() >= rec_max {
                let r = rec.take().unwrap();
                rec_level.store(0, Ordering::Relaxed);
                match r.finish(&work) {
                    Ok(()) => {
                        let _ = proxy.send_event(UserEvent::RecAutoStopped { session });
                    }
                    Err(e) => rec_fail(session, e),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Thread de reconnaissance
// ---------------------------------------------------------------------------

/// Prochain travail : dictées d'abord (latence), puis fin d'enregistrement, puis blocs en direct.
fn pick_next(queue: &mut VecDeque<Work>) -> Option<Work> {
    let i = (0..queue.len()).min_by_key(|&i| (queue[i].priority(), i))?;
    queue.remove(i)
}

/// File du fil de reconnaissance. Un enregistrement terminé n'a plus d'affichage en direct : ses
/// blocs encore en attente sont jetés, sinon ils seraient transcrits pour rien après sa
/// transcription complète (et retarderaient celle de l'enregistrement suivant).
#[derive(Default)]
struct WorkQueue {
    items: VecDeque<Work>,
    /// Sessions dont la fin d'enregistrement est arrivée (les plus récentes).
    ended: VecDeque<u64>,
}

impl WorkQueue {
    fn push(&mut self, w: Work) {
        match &w {
            Work::RecFinal { session, .. } => {
                let ended = *session;
                self.items.retain(|x| !matches!(x, Work::RecChunk { session, .. } if *session == ended));
                self.ended.push_back(ended);
                if self.ended.len() > 32 {
                    self.ended.pop_front();
                }
            }
            Work::RecChunk { session, .. } if self.ended.contains(session) => return,
            _ => {}
        }
        self.items.push_back(w);
    }

    fn next(&mut self) -> Option<Work> {
        pick_next(&mut self.items)
    }

    /// Retire la première dictée en attente.
    fn take_dictation(&mut self) -> Option<Job> {
        let i = self.items.iter().position(|w| matches!(w, Work::Take(_)))?;
        match self.items.remove(i) {
            Some(Work::Take(job)) => Some(job),
            _ => None,
        }
    }

    /// Retire le premier bloc en direct en attente : (session, décalage, audio).
    fn take_chunk(&mut self) -> Option<(u64, f64, Vec<f32>)> {
        let i = self.items.iter().position(|w| matches!(w, Work::RecChunk { .. }))?;
        match self.items.remove(i) {
            Some(Work::RecChunk { session, offset, samples16 }) => Some((session, offset, samples16)),
            _ => None,
        }
    }
}

/// Fil de reconnaissance sous surveillance : une panique (bogue) ne laisse pas la bulle bloquée
/// sur « Transcription… » ni les prises suivantes partir dans le vide. La prise en cours est
/// perdue, l'utilisateur est prévenu, le moteur est rechargé et la file reprend.
fn supervised_processing(
    cfg: Config,
    model: String,
    rx: Receiver<Work>,
    proxy: EventLoopProxy<UserEvent>,
    profile: Arc<Mutex<String>>,
    take_pending: Arc<AtomicBool>,
    discards: Discards,
) {
    // Premier lancement (Mac neuf) : pas encore de modèle. On attend qu'il soit téléchargé depuis
    // la fenêtre, en relisant la configuration (l'utilisateur a pu choisir un autre modèle).
    let (mut cfg, mut model) = (cfg, model);
    if models::resolve(&model).is_err() {
        let _ = proxy.send_event(UserEvent::SetupNeeded);
        eprintln!("aucun modèle « {model} » : en attente du téléchargement (fenêtre de bienvenue)");
        loop {
            std::thread::sleep(Duration::from_secs(2));
            if let Ok(c) = Config::load() {
                let m = super::dictation_model(&c, None);
                if models::resolve(&m).is_ok() {
                    eprintln!("modèle « {m} » disponible : chargement");
                    (cfg, model) = (c, m);
                    break;
                }
            }
            if models::resolve(&model).is_ok() {
                break;
            }
        }
    }
    let mut crashes: VecDeque<Instant> = VecDeque::new();
    loop {
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            processing_thread(
                cfg.clone(),
                model.clone(),
                &rx,
                proxy.clone(),
                profile.clone(),
                take_pending.clone(),
                discards.clone(),
            )
        }));
        if run.is_ok() {
            return; // file fermée : fin du démon
        }
        crashes.push_back(Instant::now());
        while crashes.front().is_some_and(|t| t.elapsed() > Duration::from_secs(300)) {
            crashes.pop_front();
        }
        let _ = proxy.send_event(UserEvent::Busy(false));
        if crashes.len() >= 3 {
            let _ = proxy.send_event(UserEvent::EngineFailed(
                "erreur interne répétée de la transcription : relancez vocscript (détails dans le journal)".into(),
            ));
            return;
        }
        let _ = proxy.send_event(UserEvent::Error(
            "erreur interne pendant la transcription : prise perdue, vocscript reprend".into(),
        ));
    }
}

fn processing_thread(
    cfg: Config,
    model: String,
    rx: &Receiver<Work>,
    proxy: EventLoopProxy<UserEvent>,
    profile: Arc<Mutex<String>>,
    take_pending: Arc<AtomicBool>,
    discards: Discards,
) {
    let engine = match models::resolve(&model).and_then(|p| Engine::load(&p, cfg.general.use_gpu)) {
        Ok(e) => e,
        Err(e) => {
            // Sans moteur, ce fil s'arrête : la boucle d'événements doit le savoir, sinon chaque
            // prise partirait dans le vide et la bulle resterait sur « Transcription… ».
            let _ = proxy.send_event(UserEvent::EngineFailed(format!("{e:#}")));
            return;
        }
    };
    // Préchauffage : la première inférence Metal compile les noyaux.
    let _ = engine.transcribe(
        &vec![0.0; SAMPLE_RATE as usize],
        &AsrOptions { vad: false, beam_size: 0, ..Default::default() },
        Default::default(),
    );
    let _ = proxy.send_event(UserEvent::EngineReady(engine.model_name.clone()));
    let store = if cfg.history.enabled { store::Store::open().ok() } else { None };
    if let Some(s) = &store {
        let _ = s.purge(&cfg.history);
    }
    let mut last_insert: Option<(Instant, String)> = None;
    let mut queue = WorkQueue::default();

    loop {
        if queue.items.is_empty() {
            match rx.recv() {
                Ok(w) => queue.push(w),
                Err(_) => break,
            }
        }
        while let Ok(w) = rx.try_recv() {
            queue.push(w);
        }
        let Some(work) = queue.next() else { continue };
        let dict = Dictionary::load().unwrap_or_default();
        match work {
            Work::RecChunk { session, offset, samples16 } => {
                if discards.contains(session) {
                    continue; // enregistrement supprimé : son direct ne s'affiche plus nulle part
                }
                let items = live_chunk(&cfg, &engine, &dict, offset, &samples16);
                if !items.is_empty() {
                    let _ = proxy.send_event(UserEvent::RecLive { session, items });
                }
            }
            Work::RecFinal { session, path, stereo, started } => {
                // supprimé pendant qu'il attendait son tour : rien à transcrire
                if drop_discarded(&cfg, &discards, session, &path) {
                    continue;
                }
                let _ = proxy.send_event(UserEvent::Busy(true));
                // Une dictée faite pendant cette transcription passe entre deux fenêtres de 30 s,
                // au lieu d'attendre la fin du fichier ; de même le texte en direct d'un nouvel
                // enregistrement lancé entre-temps (deux réunions enchaînées). Drapeau baissé avant
                // de vider la file : ce qui arrive ensuite le relève et sera servi à la fenêtre
                // suivante.
                let mut serve = || {
                    take_pending.store(false, Ordering::SeqCst);
                    while let Ok(w) = rx.try_recv() {
                        queue.push(w);
                    }
                    while let Some(job) = queue.take_dictation() {
                        serve_take(&cfg, &engine, &dict, &job, &profile, &mut last_insert, store.as_ref(), &proxy);
                    }
                    while let Some((live, offset, samples16)) = queue.take_chunk() {
                        if !discards.contains(live) {
                            let items = live_chunk(&cfg, &engine, &dict, offset, &samples16);
                            if std::env::var_os("VOCSCRIPT_DEBUG_REC").is_some() {
                                eprintln!(
                                    "[enregistrement {live}] bloc en direct à {offset:.0} s servi pendant la transcription de l'enregistrement {session} ({} ligne(s))",
                                    items.len()
                                );
                            }
                            if !items.is_empty() {
                                let _ = proxy.send_event(UserEvent::RecLive { session: live, items });
                            }
                        }
                        // une dictée arrivée pendant ce bloc repasse devant les suivants
                        while let Ok(w) = rx.try_recv() {
                            queue.push(w);
                        }
                        while let Some(job) = queue.take_dictation() {
                            serve_take(&cfg, &engine, &dict, &job, &profile, &mut last_insert, store.as_ref(), &proxy);
                        }
                    }
                    let _ = proxy.send_event(UserEvent::Busy(true));
                };
                let yld = pipeline::Yield { flag: take_pending.clone(), serve: &mut serve };
                match transcribe_recording(&cfg, &engine, &dict, session, &path, stereo, &proxy, Some(yld)) {
                    // Diarisation (CPU, ~7 min pour 40 min d'audio), compte rendu LLM (2 à 5 min),
                    // exports et dépôt : sans le moteur, donc hors de ce fil, pour qu'une dictée
                    // ne patiente pas derrière.
                    Ok(_) if drop_discarded(&cfg, &discards, session, &path) => {}
                    Ok((t, finish)) => {
                        let (cfg, dict, p, dq) = (cfg.clone(), dict.clone(), proxy.clone(), discards.clone());
                        let dir = path.parent().map(|p| p.to_path_buf());
                        let spawned = std::thread::Builder::new().name("rec-publish".into()).spawn(move || {
                            // Supprimé : ni diarisation, ni compte rendu (envoyé à un LLM), ni dépôt.
                            if drop_discarded(&cfg, &dq, session, &path) {
                                return;
                            }
                            let t = {
                                // une diarisation à la fois : deux réunions finies coup sur coup ne
                                // chargent pas deux fois les modèles ni ne se disputent le CPU
                                let _one =
                                    finish.diarizes().then(|| DIARIZE_ONE.lock().unwrap_or_else(|e| e.into_inner()));
                                finish.run(t, &dict)
                            };
                            if drop_discarded(&cfg, &dq, session, &path) {
                                return;
                            }
                            let discarded = || drop_discarded(&cfg, &dq, session, &path);
                            let ev = match publish_recording(&cfg, &dict, t, session, &path, started, &p, &discarded) {
                                Ok(Some(result)) => UserEvent::RecDone { session, result },
                                Ok(None) => return, // supprimé pendant le compte rendu
                                Err(_) if drop_discarded(&cfg, &dq, session, &path) => return,
                                Err(e) => rec_error(session, e, &path),
                            };
                            let _ = p.send_event(ev);
                        });
                        if let Err(e) = spawned {
                            let _ = proxy.send_event(UserEvent::RecError {
                                session,
                                msg: format!("fil de publication : {e}"),
                                dir,
                            });
                        }
                    }
                    Err(_) if drop_discarded(&cfg, &discards, session, &path) => {}
                    Err(e) => {
                        let _ = proxy.send_event(rec_error(session, e, &path));
                    }
                }
                let _ = proxy.send_event(UserEvent::Busy(false));
            }
            Work::Take(job) => {
                take_pending.store(false, Ordering::SeqCst);
                serve_take(&cfg, &engine, &dict, &job, &profile, &mut last_insert, store.as_ref(), &proxy);
            }
        }
    }
}

/// Une prise de dictée ou de commande : transcription, insertion, historique.
#[allow(clippy::too_many_arguments)]
fn serve_take(
    cfg: &Config,
    engine: &Engine,
    dict: &Dictionary,
    job: &Job,
    profile: &Arc<Mutex<String>>,
    last_insert: &mut Option<(Instant, String)>,
    store: Option<&store::Store>,
    proxy: &EventLoopProxy<UserEvent>,
) {
    let _ = proxy.send_event(UserEvent::Busy(true));
    match handle_job(cfg, engine, dict, job, profile, last_insert, store) {
        Ok(Ok(t)) => {
            let _ = proxy.send_event(UserEvent::Done(t));
        }
        Ok(Err(d)) => {
            eprintln!("{}", d.log_line());
            if let Some(msg) = d.hud_message() {
                let _ = proxy.send_event(UserEvent::Dropped(msg));
            }
        }
        Err(e) => {
            if cfg.dictation.sounds {
                play("Basso");
            }
            notify("vocscript", &format!("{e:#}"));
            let _ = proxy.send_event(UserEvent::Error(format!("{e:#}")));
        }
    }
    let _ = proxy.send_event(UserEvent::Busy(false));
}

/// Transcription rapide d'un bloc d'enregistrement pour l'affichage en direct.
fn live_chunk(cfg: &Config, engine: &Engine, dict: &Dictionary, offset: f64, samples16: &[f32]) -> Vec<(f64, String)> {
    if !crate::audio::has_voice(samples16, SAMPLE_RATE) {
        return vec![];
    }
    let opts = AsrOptions {
        language: Config::language_opt(&cfg.general.language),
        prompt: text::dictionary::whisper_prompt(dict, ""),
        threads: cfg.threads(),
        vad: cfg.general.vad,
        beam_size: 0,
        drop_annotations: true,
        adaptive_audio_ctx: cfg.dictation.fast_encoder,
        ..Default::default()
    };
    match engine.transcribe(samples16, &opts, Default::default()) {
        Ok(o) => o
            .segments
            .into_iter()
            .filter(|s| !s.text.trim().is_empty())
            .map(|s| {
                let t = text::dictionary::apply_terms(
                    s.text.trim(),
                    dict,
                    cfg.cleanup.fuzzy_vocabulary,
                    cfg.cleanup.fuzzy_threshold,
                );
                (offset + s.start, t)
            })
            .collect(),
        Err(_) => vec![],
    }
}

/// Fin d'enregistrement : transcription complète, compte rendu, historique, exports, webhooks.
#[allow(clippy::too_many_arguments)]
fn rec_error(session: u64, e: anyhow::Error, path: &std::path::Path) -> UserEvent {
    UserEvent::RecError {
        session,
        msg: format!("{e:#}\n\nAudio conservé : {}", path.display()),
        dir: path.parent().map(|p| p.to_path_buf()),
    }
}

/// Sessions d'enregistrement supprimées (essais) avant la fin de leur traitement. Partagé entre la
/// boucle d'événements, qui les marque, et les fils de transcription et de publication, qui
/// abandonnent alors le travail : pas de compte rendu LLM, d'historique, d'exports, de dépôt
/// ni de webhooks pour un enregistrement que l'utilisateur a jeté.
#[derive(Clone, Default)]
struct Discards(Arc<Mutex<Vec<u64>>>);

impl Discards {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mark(&self, session: u64) {
        let mut v = self.list();
        if !v.contains(&session) {
            v.push(session);
        }
    }

    fn contains(&self, session: u64) -> bool {
        self.list().contains(&session)
    }

    /// Retire la session de la liste : vrai si elle y était (celui qui la retire fait le ménage).
    fn take(&self, session: u64) -> bool {
        let mut v = self.list();
        match v.iter().position(|s| *s == session) {
            Some(i) => {
                v.remove(i);
                true
            }
            None => false,
        }
    }
}

/// Efface le dossier daté d'un enregistrement (audio, exports éventuels). `depot::forget` ne
/// touche qu'aux dossiers créés par vocscript dans le dossier des enregistrements.
fn forget_dir(cfg: &Config, dir: Option<&std::path::Path>) {
    match crate::depot::forget(cfg, None, dir, None) {
        Ok(f) => eprintln!(
            "supprimé : {}",
            f.dir.as_deref().map(crate::depot::tilde).unwrap_or_else(|| "rien sur le disque".into())
        ),
        Err(e) => {
            eprintln!("suppression : {e:#}");
            notify("vocscript — suppression incomplète", &format!("{e:#}"));
        }
    }
}

/// Session supprimée pendant son traitement : on s'arrête là et on efface son audio. Vrai si
/// c'était le cas (l'appelant n'envoie alors ni `RecDone` ni `RecError`).
fn drop_discarded(cfg: &Config, discards: &Discards, session: u64, path: &std::path::Path) -> bool {
    if !discards.take(session) {
        return false;
    }
    eprintln!("traitement abandonné : enregistrement supprimé");
    forget_dir(cfg, path.parent());
    true
}

/// Une seule diarisation de fin d'enregistrement à la fois (fils `rec-publish`). Priorité laissée
/// par défaut : en qualité de service « utilitaire », une diarisation a été mesurée jusqu'à 10×
/// plus lente quand le Mac est chargé (156 s au lieu de 16 à 45 s), pour aucun gain sur la dictée.
static DIARIZE_ONE: Mutex<()> = Mutex::new(());

/// Fin d'enregistrement, partie moteur : transcription du fichier, en cédant la main aux dictées
/// (`yld`). La diarisation et la mise en forme restent à faire (`Finish::run`), hors de ce fil.
#[allow(clippy::too_many_arguments)]
fn transcribe_recording(
    cfg: &Config,
    engine: &Engine,
    dict: &Dictionary,
    session: u64,
    path: &std::path::Path,
    stereo: bool,
    proxy: &EventLoopProxy<UserEvent>,
    yld: Option<pipeline::Yield<'_>>,
) -> Result<(crate::asr::Transcript, pipeline::Finish)> {
    let mut req = pipeline::Request::from_config(cfg);
    if stereo {
        req.channel_speakers = Some(cfg.transcribe.channel_speakers.clone());
    } else {
        req.diarize = cfg.transcribe.diarize && crate::diarize::models_present();
    }
    let p = proxy.clone();
    let mut last = -1;
    let progress: pipeline::Progress = Box::new(move |pct| {
        if pct != last {
            last = pct;
            let _ = p.send_event(UserEvent::RecProgress { session, pct });
        }
    });
    pipeline::transcribe_file_split(engine, cfg, dict, path, &req, Some(progress), yld)
}

/// Fin d'enregistrement, partie sans moteur : compte rendu, historique, exports, dépôt.
/// `None` : enregistrement supprimé pendant le compte rendu (`discarded` a déjà effacé l'audio),
/// rien n'est écrit.
#[allow(clippy::too_many_arguments)]
fn publish_recording(
    cfg: &Config,
    dict: &Dictionary,
    mut t: crate::asr::Transcript,
    session: u64,
    path: &std::path::Path,
    started: chrono::DateTime<chrono::Local>,
    proxy: &EventLoopProxy<UserEvent>,
    discarded: &dyn Fn() -> bool,
) -> Result<Option<RecResult>> {
    if text::llm::long_tasks_available(cfg) && !t.text().trim().is_empty() {
        // 101 = étape LLM (compte rendu + sujet) : 2 à 5 min avec un modèle gratuit.
        let _ = proxy.send_event(UserEvent::RecProgress { session, pct: 101 });
    }
    // Compte rendu puis sujet principal : le sujet nomme le fichier du dépôt et sert de titre
    // (historique, panneau).
    let (subject, mut notes) =
        text::topic::summarize_and_subject(&cfg.for_recordings(), &mut t, dict, &cfg.recorder.summary);
    if let Some(l) = &subject.llm {
        eprintln!("   LLM : {l}");
    }
    // le compte rendu prend plusieurs minutes : l'essai a souvent été jeté entre-temps
    if discarded() {
        return Ok(None);
    }
    t.title = subject.title.clone();
    if cfg.history.enabled {
        t.id = Some(store::Store::open()?.insert_transcript(&t)?);
    }
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| cfg.recorder.dir());
    let mut formats = export::parse_formats(&cfg.transcribe.formats).unwrap_or_default();
    if !formats.iter().any(|f| f == "html") {
        formats.push("html".into());
    }
    let written = export::write_all(&t, &formats, &dir, "transcription", &Default::default())?;
    let txt = match crate::depot::write(cfg, &t, &subject, &started, Some(path), Some(&dir)) {
        Ok(p) => p,
        Err(e) => {
            notes.push(format!("dépôt : {e:#}"));
            None
        }
    };
    for l in pipeline::send_webhooks(cfg, &t) {
        eprintln!("{l}");
    }
    let html = written.iter().find(|p| p.extension().and_then(|e| e.to_str()) == Some("html")).cloned();
    eprintln!("enregistrement terminé : {} — {} segment(s) — {}", t.title, t.segments.len(), dir.display());
    if let Some(p) = &txt {
        eprintln!("   dépôt : {}", p.display());
    }
    Ok(Some(RecResult {
        title: t.title.clone(),
        summary: t.summary.clone(),
        text: t
            .segments
            .iter()
            .map(|s| match &s.speaker {
                Some(sp) => format!("{sp} : {}", s.text.trim()),
                None => s.text.trim().to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        note: notes.join(" · "),
        duration: t.duration_s,
        file: txt.as_deref().map(crate::depot::tilde).unwrap_or_default(),
        dir,
        html,
        txt,
        id: t.id,
    }))
}

/// Profil et mode d'insertion applicables à l'application cible.
fn job_profile(cfg: &Config, job: &Job, default_profile: &Arc<Mutex<String>>) -> (String, String) {
    let rule = cfg.rule_for_app(&job.app.bundle_id, &job.app.name).cloned();
    let profile = rule
        .as_ref()
        .map(|r| r.profile.clone())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| lock(default_profile).clone());
    let insert_mode = rule
        .as_ref()
        .map(|r| r.insert.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| cfg.dictation.insert.clone());
    (profile, insert_mode)
}

struct Recognized {
    raw: String,
    text: String,
    lang: String,
    llm: bool,
    profile_label: String,
    insert_mode: String,
    samples16: Vec<f32>,
    duration_ms: u64,
}

/// Pourquoi une prise n'a rien donné.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropReason {
    /// Le micro n'a livré aucun échantillon.
    NoSamples,
    /// Audio reçu plus court que `min_duration_ms`.
    TooShort,
    /// Rien que des zéros (micro coupé, casque muet).
    DigitalSilence,
    /// Du signal, mais pas assez fort pour de la voix, même après normalisation.
    TooQuiet,
    /// Whisper (ou le post-traitement) ne rend aucun texte.
    NotUnderstood,
}

impl DropReason {
    fn label(self) -> &'static str {
        match self {
            Self::NoSamples => "aucun échantillon reçu",
            Self::TooShort => "trop courte",
            Self::DigitalSilence => "silence numérique (micro coupé ?)",
            Self::TooQuiet => "voix trop faible",
            Self::NotUnderstood => "rien reconnu",
        }
    }
}

/// Prise ignorée : motif et mesures (jamais de contenu audio ni de texte).
struct Dropped {
    reason: DropReason,
    stats: crate::audio::TakeStats,
    wall_ms: u64,
    device: String,
}

impl Dropped {
    fn log_line(&self) -> String {
        let s = &self.stats;
        let first = s.first_sound_ms.map(|m| format!("{m} ms")).unwrap_or_else(|| "jamais".into());
        format!(
            "prise ignorée : {} — micro « {} », audio {} ms / horloge {} ms, crête {:.4}, RMS {:.4}, 1er son à {first}, voix {} ms",
            self.reason.label(),
            self.device,
            s.audio_ms,
            self.wall_ms,
            s.peak,
            s.rms,
            s.voiced_ms
        )
    }

    /// Message bref pour la bulle d'état ; `None` quand rien ne mérite d'être signalé
    /// (prise réellement brève, à l'horloge comme en audio).
    fn hud_message(&self) -> Option<String> {
        let dev = crate::truncate(if self.device.is_empty() { "micro" } else { &self.device }, 26);
        // l'audio reçu est bien plus court que la prise : le micro n'a presque rien envoyé
        let starved = self.wall_ms >= 1000 && self.stats.audio_ms * 2 < self.wall_ms;
        match self.reason {
            DropReason::NoSamples => Some(format!("Aucun son reçu de « {dev} »")),
            DropReason::TooShort if starved => Some(format!("Presque aucun son reçu de « {dev} »")),
            DropReason::TooShort => None,
            DropReason::DigitalSilence => Some(format!("« {dev} » n'envoie que du silence — micro coupé ?")),
            DropReason::TooQuiet => Some(format!("Voix trop faible sur « {dev} »")),
            DropReason::NotUnderstood => Some("Rien reconnu dans la prise".to_string()),
        }
    }
}

/// Motifs décidés avant Whisper, sur les mesures de la prise brute.
fn precheck(stats: &crate::audio::TakeStats, min_duration_ms: u64) -> Option<DropReason> {
    if stats.audio_ms == 0 {
        Some(DropReason::NoSamples)
    } else if stats.audio_ms < min_duration_ms {
        Some(DropReason::TooShort)
    } else if stats.peak < crate::audio::DIGITAL_SILENCE {
        Some(DropReason::DigitalSilence)
    } else {
        None
    }
}

/// Reconnaissance + post-traitement d'une prise (sans insertion).
fn recognize(
    cfg: &Config,
    engine: &Engine,
    dict: &Dictionary,
    job: &Job,
    default_profile: &Arc<Mutex<String>>,
) -> Result<Result<Recognized, Dropped>> {
    let stats = crate::audio::take_stats(&job.samples, job.rate);
    let dropped = |reason| Dropped { reason, stats, wall_ms: job.wall_ms, device: job.device.clone() };
    if let Some(reason) = precheck(&stats, cfg.dictation.min_duration_ms) {
        return Ok(Err(dropped(reason)));
    }
    let duration_ms = stats.audio_ms;
    let samples16 = crate::audio::resample::resample(&job.samples, job.rate, SAMPLE_RATE);
    if super::prepare_take(&samples16).is_none() {
        return Ok(Err(dropped(DropReason::TooQuiet)));
    }
    let (profile, insert_mode) = job_profile(cfg, job, default_profile);
    let asr_profile = if job.kind == Kind::Command { "brut" } else { profile.as_str() };
    let (raw, lang) = transcribe_take_with(engine, cfg, dict, &samples16, asr_profile, Hooks::default())?;
    if raw.trim().is_empty() {
        return Ok(Err(dropped(DropReason::NotUnderstood)));
    }
    let (text, llm, profile_label) = match job.kind {
        Kind::Dictation => {
            let p = text::process_dictation(cfg, dict, &raw, &profile, &job.app.name, &lang);
            if let Some(e) = &p.llm_error {
                notify("vocscript — LLM indisponible", &format!("texte conservé sans réécriture : {e}"));
            }
            (p.text, p.llm_used, profile.clone())
        }
        Kind::Command => {
            if !cfg.llm.enabled {
                bail!("le mode commande nécessite un LLM ([llm] enabled = true)");
            }
            std::thread::sleep(Duration::from_millis(150)); // laisse le temps de relâcher les modificateurs
            let selection = insert::copy_selection().unwrap_or_default();
            let instruction = text::cleanup::clean(&raw, &cfg.cleanup);
            let ctx =
                text::llm::RewriteContext { app_name: &job.app.name, vocabulary: &dict.vocabulary, language: &lang };
            let out = text::llm::apply_instruction(cfg, &instruction, &selection, &ctx)?;
            (
                text::dictionary::apply_terms(&out, dict, cfg.cleanup.fuzzy_vocabulary, cfg.cleanup.fuzzy_threshold),
                true,
                "commande".to_string(),
            )
        }
    };
    if text.trim().is_empty() {
        return Ok(Err(dropped(DropReason::NotUnderstood)));
    }
    Ok(Ok(Recognized { raw, text, lang, llm, profile_label, insert_mode, samples16, duration_ms }))
}

fn handle_job(
    cfg: &Config,
    engine: &Engine,
    dict: &Dictionary,
    job: &Job,
    default_profile: &Arc<Mutex<String>>,
    last_insert: &mut Option<(Instant, String)>,
    store: Option<&store::Store>,
) -> Result<Result<String, Dropped>> {
    // Une nouvelle dictée clôt la surveillance des corrections de la précédente.
    super::learn::cancel();
    let r = match recognize(cfg, engine, dict, job, default_profile)? {
        Ok(r) => r,
        Err(d) => return Ok(Err(d)),
    };
    // Espace automatique entre deux dictées consécutives dans la même application.
    let mut to_insert = r.text.clone();
    if let Some((t, app)) = last_insert.as_ref()
        && job.kind == Kind::Dictation
        && app == &job.app.bundle_id
        && t.elapsed().as_secs() < cfg.dictation.smart_spacing_s
        && !to_insert.starts_with(['\n', ' ', '.', ',', ';', ':', '!', '?', ')'])
    {
        to_insert.insert(0, ' ');
    }
    insert::insert(&to_insert, &r.insert_mode, cfg.dictation.restore_clipboard)?;
    if job.kind == Kind::Dictation && r.insert_mode != "clipboard" {
        super::learn::watch(cfg, &r.text, job.app.pid, &job.app.name);
    }
    *last_insert = Some((Instant::now(), job.app.bundle_id.clone()));
    let latency = job.released_at.elapsed().as_millis() as i64;
    if let Some(st) = store {
        let audio_path =
            if cfg.dictation.keep_audio { save_take(&r.samples16).unwrap_or_default() } else { String::new() };
        st.insert_dictation(&store::Dictation {
            app: if job.app.name.is_empty() { job.app.bundle_id.clone() } else { job.app.name.clone() },
            profile: r.profile_label,
            raw_text: r.raw,
            final_text: r.text.clone(),
            duration_ms: r.duration_ms as i64,
            latency_ms: latency,
            model: engine.model_name.clone(),
            language: r.lang,
            audio_path,
            llm: r.llm,
            ..Default::default()
        })?;
    }
    if crate::logstamp::content_free() {
        // Journal en fichier : des mesures, jamais le texte (il est dans l'historique, purgeable).
        eprintln!(
            "dictée insérée : {} mot(s), {} caractères, audio {:.1} s, latence {latency} ms → {}",
            r.text.split_whitespace().count(),
            r.text.chars().count(),
            r.duration_ms as f64 / 1000.0,
            if job.app.name.is_empty() { "application inconnue" } else { &job.app.name }
        );
    } else {
        eprintln!("[{latency} ms] {}", r.text.replace('\n', " ⏎ "));
    }
    Ok(Ok(r.text))
}

// ---------------------------------------------------------------------------
// Barre des menus
// ---------------------------------------------------------------------------

fn parse_hotkey(s: &str) -> Result<HotKey> {
    s.parse::<HotKey>().with_context(|| format!("raccourci invalide : « {s} » (ex. alt+space, ctrl+alt+d, F13)"))
}

struct Tray {
    icon: TrayIcon,
    /// Symbole affiché ; `None` : les symboles système sont indisponibles, titre en texte.
    glyph: Option<Glyph>,
    status: MenuItem,
    last: MenuItem,
    profiles: Vec<(String, CheckMenuItem)>,
    record_id: Option<MenuId>,
    listen: CheckMenuItem,
    copy_last_id: MenuId,
    open_main_id: MenuId,
    settings_id: MenuId,
    /// « Rechercher les mises à jour… », renommé quand une nouvelle version est trouvée.
    updates: MenuItem,
    quit_id: MenuId,
}

fn build_tray(
    cfg: &Config,
    current: &str,
    hints: &[String],
    record_label: Option<&str>,
    listening: bool,
) -> Result<Tray> {
    let menu = Menu::new();
    let status = MenuItem::new("Chargement du modèle…", false, None);
    menu.append(&status)?;
    for h in hints {
        menu.append(&MenuItem::new(h, false, None))?;
    }
    menu.append(&PredefinedMenuItem::separator())?;
    let record = record_label.map(|l| MenuItem::new(format!("Enregistrer ({l})"), true, None));
    if let Some(r) = &record {
        menu.append(r)?;
    }
    let where_ = if cfg.listen.remote.trim().is_empty() {
        "ce Mac".to_string()
    } else {
        crate::netguard::host_of(&cfg.listen.remote)
            .map(|h| h.split('.').next().unwrap_or(&h).to_string())
            .unwrap_or_else(|| "serveur".into())
    };
    let listen = CheckMenuItem::new(format!("Écoute continue (transcription : {where_})"), true, listening, None);
    menu.append(&listen)?;
    let sub = Submenu::new("Profil", true);
    let mut profiles = Vec::new();
    for (name, p) in &cfg.profiles {
        let label = if p.llm && !cfg.llm.enabled { format!("{name} (LLM désactivé)") } else { name.clone() };
        let item = CheckMenuItem::new(label, true, name == current, None);
        sub.append(&item)?;
        profiles.push((name.clone(), item));
    }
    let last = MenuItem::new("Copier la dernière dictée", false, None);
    let open_main = MenuItem::new("Ouvrir vocscript…", true, None);
    let settings = MenuItem::new("Réglages…", true, None);
    let updates = MenuItem::new("Rechercher les mises à jour…", true, None);
    let quit = MenuItem::new("Quitter vocscript", true, None);
    menu.append(&open_main)?;
    menu.append(&settings)?;
    menu.append(&updates)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&sub)?;
    menu.append(&last)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit)?;
    let icon = TrayIconBuilder::new()
        .with_tooltip("vocscript")
        // Position mémorisée : glissée avec ⌘ près de l'horloge, l'icône y reste (sinon macOS la
        // place à gauche des autres, là où l'encoche la cache en premier).
        .with_autosave_name(crate::config::BUNDLE_ID)
        .with_menu(Box::new(menu))
        .build()
        .context("création de l'icône de barre des menus")?;
    // Symbole système ; à défaut (symbole introuvable), le nom en texte plutôt qu'une icône vide.
    let glyph = if trayicon::set(&icon, Glyph::Loading) {
        Some(Glyph::Loading)
    } else {
        icon.set_title(Some("vocscript"));
        None
    };
    Ok(Tray {
        record_id: record.map(|p| p.id().clone()),
        listen,
        copy_last_id: last.id().clone(),
        open_main_id: open_main.id().clone(),
        settings_id: settings.id().clone(),
        updates,
        quit_id: quit.id().clone(),
        glyph,
        icon,
        status,
        last,
        profiles,
    })
}

// ---------------------------------------------------------------------------
// Boucle principale
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Hotkey,
    Key,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum RecState {
    Idle,
    Recording { kind: Kind, trigger: Trigger, pressed_at: Instant, latched: bool, confirmed: bool },
}

/// Au-delà, un événement clavier traité en retard est signalé dans le journal (fil principal
/// ralenti : mémoire saturée, swap).
const KEY_LAG_LOG: Duration = Duration::from_millis(150);

/// Note un événement de la touche traité en retard (sa lecture n'en dépend plus, mais le retard
/// dit que le Mac rame). Aucune frappe n'est journalisée.
fn log_key_lag(what: &str, at: Instant) {
    let lag = Instant::now().saturating_duration_since(at);
    if lag >= KEY_LAG_LOG {
        eprintln!("Fn : {what} traité avec {} ms de retard", lag.as_millis());
    }
}

/// Durée maximale d'une dictée telle qu'on la dit (« 10 min », « 1 min 30 s », « 45 s »).
/// Même plancher de 5 s que le fil audio.
/// Essai caché : VOCSCRIPT_TEST_MIC_OK=1 ne signale jamais le micro muet (démon de test sur une
/// entrée silencieuse, pour voir la bulle telle qu'en dictée réelle).
fn test_mic_ok() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VOCSCRIPT_TEST_MIC_OK").is_some())
}

/// Fenêtre d'alerte avant la limite `max` (voir `LIMIT_WARN_BEFORE`) : aucune sous une minute.
fn limit_window(max: Duration) -> Option<Duration> {
    (max >= LIMIT_WARN_BEFORE * 2).then(|| (max / 4).clamp(LIMIT_WARN_BEFORE, LIMIT_WINDOW_MAX))
}

/// Temps restant dans la bulle : « 1:45 », puis « 25 s » dans les dernières secondes.
fn left_label(secs: u64) -> String {
    if secs > LIMIT_WARN_BEFORE.as_secs() { format!("{}:{:02}", secs / 60, secs % 60) } else { format!("{secs} s") }
}

fn limit_label(max_duration_s: u64) -> String {
    let s = max_duration_s.max(5);
    match (s / 60, s % 60) {
        (0, r) => format!("{r} s"),
        (m, 0) => format!("{m} min"),
        (m, r) => format!("{m} min {r} s"),
    }
}

/// Mode Enregistrement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecPhase {
    Hidden,
    Recording,
    Paused,
    Busy,
    Done,
}

type Target = EventLoopWindowTarget<UserEvent>;

struct Daemon {
    cfg: Config,
    proxy: EventLoopProxy<UserEvent>,
    audio_tx: Sender<AudioCmd>,
    manager: GlobalHotKeyManager,
    escape: HotKey,
    escape_on: bool,
    hotkey: Option<HotKey>,
    hk_label: String,
    cmd_hotkey: Option<HotKey>,
    record_hotkey: Option<HotKey>,
    record_via_trigger: bool,
    record_label: Option<String>,
    trigger: Option<TriggerKey>,
    hints: Vec<String>,
    no_tray: bool,
    tray: Option<Tray>,
    hud: Option<Hud>,
    panel: Option<RecPanel>,
    state: RecState,
    /// Automate de la touche de déclenchement (Fn), voir `fnkey`.
    fnk: FnKey,
    rec_phase: RecPhase,
    rec_session: u64,
    rec_result: Option<RecResult>,
    /// Sessions supprimées pendant leur transcription : le traitement s'arrête à la prochaine étape
    /// et leurs fichiers sont effacés (partagé avec les fils de transcription et de publication).
    rec_discard: Discards,
    /// Bulle d'état affichée brièvement (« prêt ») : à masquer à cette échéance.
    hud_until: Option<Instant>,
    /// Dernière recréation de la bulle d'état (au plus une toutes les 30 s).
    hud_rebuilt: Option<Instant>,
    /// Accessibilité absente au démarrage : prochaine vérification (voir `tick`).
    ax_check: Option<Instant>,
    level: Arc<AtomicU32>,
    rec_level: Arc<AtomicU32>,
    profile: Arc<Mutex<String>>,
    hud_busy: bool,
    busy: bool,
    ready: bool,
    last_text: String,
    quit: bool,
    /// Écoute continue en cours.
    listen: Option<crate::listen::Handle>,
    /// Trace de la touche de déclenchement pour le journal (des durées, jamais de contenu) :
    /// instants du dernier appui et du dernier relâchement, durée du dernier appui.
    fn_down: Option<Instant>,
    fn_up: Option<Instant>,
    fn_press_ms: u64,
    /// Appui resté sans effet (appui isolé, maintien trop bref) : suivi de près par un nouvel
    /// appui, c'était sans doute un double appui trop lent, et le journal le dit.
    fn_missed: Option<(Instant, &'static str)>,
    /// Mesures du micro de la prise en cours (partagées avec le fil audio).
    mic: Arc<MicProbe>,
    /// Micro muet déjà signalé dans la bulle pour la prise en cours.
    mic_warned: bool,
    /// « Ouverture du micro… » affiché pour la prise en cours.
    mic_opening: bool,
    /// Décompte affiché avant la durée maximale de la prise en cours (secondes restantes).
    limit_left: Option<u64>,
    /// Enregistrements arrêtés dont le traitement n'est pas fini (transcription, compte rendu).
    rec_finishing: Vec<u64>,
    /// Instant du dernier arrêt d'enregistrement demandé (garde contre un double appui).
    rec_stopped_at: Option<Instant>,
    /// Le moteur n'a pas pu être chargé (motif) : aucune dictée possible.
    engine_error: Option<String>,
    /// Modèle chargé (ligne d'état du menu).
    model_name: String,
    /// Prochaine vérification de santé.
    health_at: Instant,
    /// Saisie sécurisée de macOS vue active à la dernière vérification.
    secure_input: bool,
    /// Fenêtre principale (créée à la demande, détruite à la fermeture).
    main_win: Option<MainWindow>,
    /// Adresse du hub intégré (démarré à la première ouverture de la fenêtre).
    main_url: Option<String>,
    app_menu: Option<AppMenu>,
    /// Premier lancement : aucun modèle installé.
    setup_needed: bool,
    /// Relance demandée (autorisation accordée, réglage) : faite dès que vocscript est au repos.
    /// Contient la page à rouvrir dans la fenêtre principale.
    relaunch: Option<String>,
    /// Relance différée par une conversation écoutée : déjà dit dans le journal.
    relaunch_wait_logged: bool,
    /// Recherche automatique des mises à jour : prochaine échéance (secondes Unix), recherche en
    /// cours, version plus récente trouvée.
    update_next: u64,
    update_checking: bool,
    update_available: Option<String>,
    /// Prochain envoi de l'état à la fenêtre principale (autorisations accordées entre-temps).
    main_poll: Option<Instant>,
    /// Page affichée dans la fenêtre principale (rouverte après une relance).
    main_page: String,
    /// Réglage illisible ou aucun raccourci au démarrage : la fenêtre s'ouvre sur Réglages > Dictée.
    bad_setting: bool,
    /// Application au premier plan avant l'ouverture de la fenêtre (rendue à la fermeture).
    main_prev_app: Option<i32>,
    /// Premier lancement : ni configuration ni assistant terminé.
    first_run: bool,
    /// Code de sortie du processus (75 : relance par l'agent de connexion).
    exit_code: i32,
}

/// État de l'écoute continue choisi dans le menu, gardé d'un lancement à l'autre.
fn listen_state_path() -> PathBuf {
    crate::config::base_dir().join("listen.state")
}

fn listen_wanted(cfg: &Config) -> bool {
    match std::fs::read_to_string(listen_state_path()) {
        Ok(s) => s.trim() == "on",
        Err(_) => cfg.listen.enabled,
    }
}

impl Daemon {
    fn sound(&self, s: &str) {
        if self.cfg.dictation.sounds {
            play(s);
        }
    }

    fn escape(&mut self, on: bool) {
        if on != self.escape_on {
            let _ = if on { self.manager.register(self.escape) } else { self.manager.unregister(self.escape) };
            self.escape_on = on;
        }
    }

    fn trigger_label(&self) -> &str {
        self.trigger.map(|t| t.label).unwrap_or("la touche")
    }

    fn init(&mut self, elwt: &Target) {
        let listening = listen_wanted(&self.cfg);
        if !self.no_tray {
            match build_tray(&self.cfg, &lock(&self.profile), &self.hints, self.record_label.as_deref(), listening) {
                Ok(t) => self.tray = Some(t),
                Err(e) => eprintln!("icône indisponible : {e:#}"),
            }
        }
        if self.cfg.dictation.overlay {
            match Hud::new(elwt) {
                Ok(h) => self.hud = Some(h),
                Err(e) => eprintln!("bulle d'état indisponible : {e:#}"),
            }
        }
        if self.record_label.is_some() {
            let p = self.proxy.clone();
            match RecPanel::new(
                move |m| {
                    let _ = p.send_event(UserEvent::Ui(m));
                },
                self.cfg.recorder.hide_from_capture,
            ) {
                Ok(w) => self.panel = Some(w),
                Err(e) => eprintln!("panneau d'enregistrement indisponible : {e:#}"),
            }
        }
        if listening {
            self.listen_start();
        }
        let now = crate::update::unix_now();
        let next = crate::update::auto_state(now).next_at;
        self.update_next = crate::update::first_check(next, now, crate::update::first_delay_s());
        let marker = crate::config::base_dir().join("open-on-start");
        if let Ok(page) = std::fs::read_to_string(&marker) {
            let _ = std::fs::remove_file(&marker);
            self.open_main(elwt, page.trim());
        } else if self.bad_setting && !self.first_run {
            self.open_main(elwt, "reglages/dictee");
        } else if self.first_run {
            // Mac neuf (pas de configuration au lancement) et assistant jamais terminé
            let _ = std::fs::write(crate::config::base_dir().join("setup-started"), "");
            self.open_main(elwt, "bienvenue");
        }
        // Essai caché : VOCSCRIPT_TEST_MAIN="2000:close;5000:open" envoie des commandes à la
        // fenêtre principale (fermer, relancer…) aux instants donnés, comme si la page les envoyait.
        if let Ok(script) = std::env::var("VOCSCRIPT_TEST_MAIN") {
            let p = self.proxy.clone();
            std::thread::spawn(move || {
                let t0 = Instant::now();
                for step in script.split(';') {
                    let Some((ms, cmd)) = step.split_once(':') else { continue };
                    let Ok(ms) = ms.trim().parse::<u64>() else { continue };
                    if let Some(rest) = Duration::from_millis(ms).checked_sub(t0.elapsed()) {
                        std::thread::sleep(rest);
                    }
                    let msg = match cmd.trim() {
                        "open" => serde_json::json!({ "cmd": "test_open" }),
                        c => serde_json::json!({ "cmd": c, "page": "autorisations" }),
                    };
                    let _ = p.send_event(UserEvent::MainUi(msg.to_string()));
                }
            });
        }
        // Essai caché : VOCSCRIPT_TEST_TAKE_EARLY=n lance une prise de n ms dès le lancement, avant
        // que le modèle soit chargé (démon de test isolé).
        if let Some(ms) = std::env::var("VOCSCRIPT_TEST_TAKE_EARLY").ok().and_then(|v| v.parse::<u64>().ok()) {
            let p = self.proxy.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                let _ = p.send_event(UserEvent::TestTake(true));
                std::thread::sleep(Duration::from_millis(ms));
                let _ = p.send_event(UserEvent::TestTake(false));
            });
        }
    }

    // --- écoute continue --------------------------------------------------------

    fn listen_start(&mut self) {
        if self.listen.is_some() {
            return;
        }
        let p = Mutex::new(self.proxy.clone());
        let sink: crate::listen::Sink = Arc::new(move |e| {
            let _ = lock(&p).send_event(UserEvent::Listen(e));
        });
        // Essai caché : VOCSCRIPT_TEST_LISTEN_FILE=f.wav écoute ce fichier à vitesse réelle au lieu
        // du micro (démon de test isolé).
        let args = crate::listen::ListenArgs {
            file: std::env::var_os("VOCSCRIPT_TEST_LISTEN_FILE").map(PathBuf::from),
            realtime: true,
            ..Default::default()
        };
        let h = crate::listen::spawn(self.cfg.clone(), args, sink);
        self.listen = Some(h);
        self.listen_sync();
        if let Some(t) = &self.tray {
            t.listen.set_checked(true);
        }
    }

    /// La conversation en cours est transcrite et déposée en arrière-plan.
    fn listen_stop(&mut self) {
        if let Some(h) = self.listen.take() {
            h.stop.store(true, Ordering::SeqCst);
            eprintln!("écoute continue : arrêtée");
        }
        if let Some(t) = &self.tray {
            t.listen.set_checked(false);
        }
    }

    fn listen_toggle(&mut self) {
        let on = self.listen.is_none();
        if on {
            self.listen_start();
        } else {
            self.listen_stop();
        }
        let _ = std::fs::write(listen_state_path(), if on { "on\n" } else { "off\n" });
    }

    /// Pas d'écoute pendant une dictée ou un enregistrement : ce texte a déjà sa place.
    fn listen_sync(&self) {
        if let Some(h) = &self.listen {
            let busy = matches!(self.state, RecState::Recording { .. })
                || matches!(self.rec_phase, RecPhase::Recording | RecPhase::Paused);
            h.paused.store(busy, Ordering::SeqCst);
        }
    }

    fn on_listen(&mut self, e: ListenEvent) {
        match e {
            ListenEvent::Started { device, backend } => eprintln!("écoute continue : {device} → {backend}"),
            ListenEvent::Text { .. } => {} // jamais dans le journal
            ListenEvent::Deposited { title, duration_s, words, path } => {
                let file = path.as_deref().map(crate::depot::tilde).unwrap_or_default();
                // Pas de notification : l'utilisateur n'en veut pas (19/11), le journal suffit.
                eprintln!(
                    "écoute continue : conversation déposée : {title} — {} — {words} mots — {file}",
                    crate::asr::fmt_clock(duration_s)
                );
            }
            ListenEvent::Skipped { duration_s, words } => {
                eprintln!(
                    "écoute continue : conversation ignorée : {words} mot(s), {}",
                    crate::asr::fmt_clock(duration_s)
                )
            }
            ListenEvent::Warning(w) => eprintln!("écoute continue : {w}"),
            ListenEvent::Stopped => {
                if self.listen.as_ref().is_some_and(|h| h.is_finished()) {
                    self.listen = None;
                    if let Some(t) = &self.tray {
                        t.listen.set_checked(false);
                    }
                    notify("vocscript", "écoute continue arrêtée (voir ~/Library/Logs/vocscript.log)");
                }
            }
        }
    }

    // --- prises de dictée (insertion directe) ---------------------------------

    fn start(&mut self, elwt: &Target, kind: Kind, trigger: Trigger, confirmed: bool) {
        if self.setup_needed {
            self.hud_warn(elwt, "Aucun modèle installé : terminez la configuration dans vocscript");
            self.open_main(elwt, "bienvenue");
            return;
        }
        let app = frontmost_app();
        // Mesures de la prise précédente effacées avant que le fil audio n'ouvre le micro.
        self.mic.begin("", false);
        self.mic_warned = false;
        self.mic_opening = false;
        self.limit_left = None;
        if let Some(h) = &mut self.hud {
            h.limit(None);
        }
        let _ = self.audio_tx.send(AudioCmd::Start(kind, app));
        let latched = trigger == Trigger::Hotkey && self.cfg.dictation.mode == "toggle";
        self.state = RecState::Recording { kind, trigger, pressed_at: Instant::now(), latched, confirmed: false };
        if confirmed {
            self.confirm(elwt);
        }
    }

    /// La prise devient visible : son, bulle d'état, Échap pour annuler.
    fn confirm(&mut self, elwt: &Target) {
        let RecState::Recording { confirmed, .. } = &mut self.state else { return };
        *confirmed = true;
        self.hud_until = None;
        self.escape(true);
        self.sound("Tink");
        self.hud_refresh(elwt);
    }

    fn hud_refresh(&mut self, elwt: &Target) {
        let RecState::Recording { kind, trigger, latched, confirmed: true, .. } = self.state else { return };
        let stop_key = if trigger == Trigger::Key { self.trigger_label().to_string() } else { self.hk_label.clone() };
        let (mode, label) = match (kind, latched) {
            (Kind::Command, true) => ("command", format!("Commande · {stop_key} pour appliquer")),
            (Kind::Command, false) => ("command", "Commande · relâchez pour appliquer".to_string()),
            (_, true) => ("free", format!("Mains libres · {stop_key} pour terminer")),
            (_, false) if trigger == Trigger::Key => ("hold", format!("Relâchez {stop_key} pour insérer")),
            (_, false) => ("hold", "Relâchez pour insérer".to_string()),
        };
        let label = match self.limit_left {
            Some(s) => {
                format!("Arrêt dans {} · limite de {}", left_label(s), limit_label(self.cfg.dictation.max_duration_s))
            }
            None => label,
        };
        if let Some(h) = &mut self.hud {
            if self.mic_opening {
                h.show(elwt, "hint", "Ouverture du micro…"); // gardé tant que le micro s'ouvre
            } else {
                h.show(elwt, mode, &label);
            }
        }
        self.hud_busy = false;
    }

    fn stop(&mut self, elwt: &Target) {
        if !matches!(self.state, RecState::Recording { .. }) {
            return;
        }
        let _ = self.audio_tx.send(AudioCmd::Stop(Instant::now()));
        self.escape(false);
        self.state = RecState::Idle;
        self.sound("Pop");
        // Modèle encore en chargement (juste après le lancement) : la prise attend son tour au
        // lieu d'être refusée, et la bulle dit pourquoi le texte tarde.
        let label = if self.ready { "Transcription…" } else { "Chargement du modèle…" };
        if let Some(h) = &mut self.hud {
            h.show(elwt, "busy", label);
            self.hud_busy = true;
        }
    }

    /// Message d'alerte dans la bulle (4,5 s) : micro indisponible, prise ignorée, erreur. Sans
    /// lui, ces cas ne laissaient rien à l'écran. Une prise en cours garde sa propre bulle.
    fn hud_warn(&mut self, elwt: &Target, msg: &str) {
        if matches!(self.state, RecState::Recording { confirmed: true, .. }) {
            return;
        }
        if let Some(h) = &mut self.hud {
            h.show(elwt, "warn", msg);
            self.hud_busy = false;
            self.hud_until = Some(Instant::now() + Duration::from_millis(4500));
        }
    }

    /// Appui isolé sur la touche : rappel bref, pour voir qu'elle a été reçue.
    fn tap_hint(&mut self, elwt: &Target) {
        if !self.cfg.dictation.tap_hint || self.state != RecState::Idle || self.hud_busy {
            return;
        }
        let key = self.trigger_label().to_string();
        if let Some(h) = &mut self.hud {
            h.show(elwt, "hint", &format!("Un seul appui sur {key} · double appui ou maintien pour dicter"));
            self.hud_until = Some(Instant::now() + Duration::from_millis(1800));
        }
    }

    /// Micro coupé ou muet pendant une prise : la bulle le dit tout de suite, au lieu de laisser
    /// dicter dans le vide. Elle redevient normale dès que du son arrive.
    fn mic_check(&mut self, elwt: &Target, started: Instant) {
        // Micro encore en cours d'ouverture : ce n'est pas un micro muet. La bulle le dit, parce
        // que ce qui est prononcé pendant ce temps n'est pas capté.
        let Some(opened) = self.mic.opened_at() else {
            if !self.mic_opening && started.elapsed() >= MIC_OPENING_AFTER {
                self.mic_opening = true;
                if let Some(h) = &mut self.hud {
                    h.show(elwt, "hint", "Ouverture du micro…");
                }
            }
            return;
        };
        if self.mic_opening {
            self.mic_opening = false;
            self.hud_refresh(elwt);
        }
        let muted = self.mic.muted();
        let silent =
            self.mic.peak() < DIGITAL_SILENCE && (muted || opened.elapsed() >= MIC_SILENT_AFTER) && !test_mic_ok();
        if silent == self.mic_warned {
            return;
        }
        self.mic_warned = silent;
        if silent {
            let msg = mic_problem_message(&self.mic.device(), muted, self.mic.frames() == 0);
            eprintln!("micro : {msg}");
            if muted {
                self.sound("Basso"); // certain (drapeau « muet » de macOS) : alerte sonore
            }
            if let Some(h) = &mut self.hud {
                h.show(elwt, "warn", &msg);
            }
        } else {
            eprintln!("micro : le son arrive de nouveau");
            self.hud_refresh(elwt);
        }
    }

    /// Approche de la durée maximale d'une dictée (voir `LIMIT_WARN_BEFORE`) : jauge de la bulle
    /// mise à jour à chaque minuterie, texte à chaque seconde, un son discret à l'entrée dans la
    /// fenêtre d'alerte et un autre au début des dernières secondes. La prise s'arrête seule à la
    /// limite (fil audio).
    fn limit_check(&mut self, elwt: &Target, started: Instant) {
        let max = Duration::from_secs(self.cfg.dictation.max_duration_s.max(5));
        let Some(window) = limit_window(max) else { return }; // limite très courte : pas d'alerte
        let Some(left) = max.checked_sub(started.elapsed()) else { return };
        if left > window {
            return;
        }
        let secs = left.as_secs() + 1;
        let urgent = secs <= LIMIT_WARN_BEFORE.as_secs();
        if let Some(h) = &mut self.hud {
            h.limit(Some((left.as_secs_f64() / window.as_secs_f64(), urgent)));
        }
        if self.limit_left == Some(secs) {
            return;
        }
        let was_urgent = self.limit_left.is_some_and(|s| s <= LIMIT_WARN_BEFORE.as_secs());
        if self.limit_left.is_none() {
            eprintln!(
                "dictée : arrêt automatique dans {} (limite de {})",
                left_label(secs),
                limit_label(self.cfg.dictation.max_duration_s)
            );
        }
        if urgent && !was_urgent {
            self.sound("Ping");
        } else if self.limit_left.is_none() {
            self.sound("Purr"); // distinct de « Tink » (début de prise)
        }
        self.limit_left = Some(secs);
        if !self.mic_warned && !self.mic_opening {
            self.hud_refresh(elwt);
        }
    }

    /// Durée de la prise en cours, pour le journal.
    fn take_secs(&self) -> f64 {
        match self.state {
            RecState::Recording { pressed_at, .. } => pressed_at.elapsed().as_secs_f64(),
            RecState::Idle => 0.0,
        }
    }

    fn cancel(&mut self, audible: bool) {
        if matches!(self.state, RecState::Recording { .. }) {
            let _ = self.audio_tx.send(AudioCmd::Cancel);
        }
        self.escape(false);
        self.state = RecState::Idle;
        self.hud_hide();
        if audible {
            self.sound("Funk");
        }
    }

    fn hud_hide(&mut self) {
        if let Some(h) = &mut self.hud {
            h.hide();
        }
        self.hud_busy = false;
    }

    // --- touche Fn ------------------------------------------------------------

    fn on_key(&mut self, elwt: &Target, ev: KeyEvent) {
        if std::env::var_os("VOCSCRIPT_DEBUG_KEYS").is_some() {
            eprintln!("[touche] {ev:?} (phase {:?})", self.fnk.phase());
        }
        match ev {
            KeyEvent::SpaceCombo => {
                if !self.record_via_trigger {
                    return;
                }
                if self.fnk.space() == Some(Act::Cancel) {
                    self.cancel(false);
                }
                self.record_toggle();
            }
            KeyEvent::TriggerDown(at) => {
                log_key_lag("appui", at);
                let key = self.trigger_label().to_string();
                // Intervalle depuis le relâchement précédent : c'est lui qui fait un double appui.
                let gap = self.fn_up.map(|u| at.saturating_duration_since(u).as_millis() as u64).unwrap_or(0);
                self.fn_down = Some(at);
                if self.fnk.at_rest() {
                    match self.state {
                        RecState::Idle if self.engine_error.is_some() => {
                            let why = self.engine_error.clone().unwrap_or_default();
                            self.hud_warn(elwt, &format!("Modèle indisponible : {}", crate::truncate(&why, 48)));
                            self.fnk.consume();
                            return;
                        }
                        RecState::Idle => {}
                        RecState::Recording { latched: true, .. } => {
                            eprintln!("{key} : fin des mains libres après {:.1} s → transcription", self.take_secs());
                            self.stop(elwt);
                            self.fnk.consume();
                            return;
                        }
                        RecState::Recording { .. } => return,
                    }
                }
                let window = self.fnk.window().as_millis();
                match self.fnk.down(at) {
                    Some(Act::Start) => {
                        if let Some((when, what)) = self.fn_missed.take()
                            && at.saturating_duration_since(when) < MISSED_TAP_WINDOW
                        {
                            eprintln!(
                                "{key} : nouvel appui {gap} ms après {what} (délai de double appui : {window} ms) — double appui trop lent ?"
                            );
                        }
                        self.start(elwt, Kind::Dictation, Trigger::Key, false)
                    }
                    Some(Act::Restart) => {
                        eprintln!(
                            "{key} : second appui {gap} ms après le relâchement, délai de {window} ms dépassé : nouvelle prise"
                        );
                        self.cancel(false);
                        self.start(elwt, Kind::Dictation, Trigger::Key, false);
                    }
                    Some(Act::HandsFree) => {
                        eprintln!(
                            "{key} : double appui → mains libres (1er appui {} ms, intervalle {gap} ms)",
                            self.fn_press_ms
                        );
                        self.hands_free(elwt);
                    }
                    Some(Act::StartHandsFree) => {
                        eprintln!(
                            "{key} : double appui reconnu malgré un traitement en retard → mains libres (1er appui {} ms, intervalle {gap} ms)",
                            self.fn_press_ms
                        );
                        self.start(elwt, Kind::Dictation, Trigger::Key, false);
                        self.hands_free(elwt);
                    }
                    Some(Act::Stop) => {
                        eprintln!("{key} : fin des mains libres après {:.1} s → transcription", self.take_secs());
                        self.stop(elwt)
                    }
                    _ => {}
                }
            }
            KeyEvent::TriggerUp(at) => {
                log_key_lag("relâchement", at);
                let key = self.trigger_label().to_string();
                let press = self.fn_down.map(|d| at.saturating_duration_since(d).as_millis() as u64).unwrap_or(0);
                self.fn_press_ms = press;
                self.fn_up = Some(at);
                match self.fnk.up(at) {
                    Some(Act::Stop) => {
                        eprintln!("{key} : maintien de {press} ms relâché → transcription");
                        if press < SHORT_HOLD_MS {
                            self.fn_missed = Some((at, "un maintien bref"));
                        }
                        self.stop(elwt)
                    }
                    Some(Act::Unhold) => {
                        eprintln!("{key} : appui bref ({press} ms) reconnu malgré un traitement en retard")
                    }
                    _ => {}
                }
            }
            KeyEvent::Combo { .. } => {
                // Fn+flèche, Fn+Suppr… : ce n'était pas une dictée.
                if self.fnk.combo() == Some(Act::Cancel) {
                    self.cancel(false);
                }
            }
        }
    }

    /// Double appui : la prise en cours continue, en mains libres, jusqu'au prochain appui.
    fn hands_free(&mut self, elwt: &Target) {
        if let RecState::Recording { latched, .. } = &mut self.state {
            *latched = true;
        }
        self.confirm(elwt);
    }

    // --- minuteries -----------------------------------------------------------

    fn tick(&mut self, elwt: &Target) {
        let now = Instant::now();
        if self.relaunch.is_some() {
            self.try_relaunch();
        }
        // horloge murale : une veille du Mac compte dans le jour qui sépare deux recherches
        if !self.update_checking && crate::update::unix_now() >= self.update_next {
            self.update_check_start();
        }
        if self.main_poll.is_some_and(|t| now >= t) {
            self.main_poll = self.main_win.as_ref().map(|_| now + MAIN_POLL);
            self.push_state();
        }
        if self.ax_check.is_some_and(|t| now >= t) {
            self.ax_check = Some(now + AX_POLL);
            self.on_accessibility_check();
        }
        if self.hud_until.is_some_and(|t| now >= t) {
            self.hud_until = None;
            if self.state == RecState::Idle && !self.hud_busy {
                self.hud_hide();
            }
        }
        if self.hud.as_mut().is_some_and(|h| h.is_stale())
            && self.hud_rebuilt.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(30))
        {
            // WebKit croit la bulle cachée (fenêtre vide, donc invisible) : on la recrée.
            self.hud_rebuilt = Some(now);
            let (mode, label) = self.hud.take().map(|h| h.last.clone()).unwrap_or_default();
            match Hud::with_state(elwt, &mode, &label) {
                Ok(h) => {
                    eprintln!("bulle d'état invisible pour WebKit : recréée");
                    self.hud = Some(h);
                }
                Err(e) => eprintln!("bulle d'état : recréation impossible : {e:#}"),
            }
        }
        match self.fnk.timer(now) {
            Some(Act::ConfirmHold) => self.confirm(elwt),
            Some(Act::Cancel) => {
                // appui isolé : on abandonne la capture silencieuse
                eprintln!(
                    "{} : appui isolé de {} ms, sans second appui sous {} ms : rien n'est dicté",
                    self.trigger_label(),
                    self.fn_press_ms,
                    self.fnk.window().as_millis()
                );
                self.fn_missed = Some((now, "un appui isolé"));
                self.cancel(false);
                self.tap_hint(elwt);
            }
            _ => {}
        }
        if let RecState::Recording { confirmed: true, pressed_at, .. } = self.state {
            self.mic_check(elwt, pressed_at);
            self.limit_check(elwt, pressed_at);
        }
        if now >= self.health_at {
            self.health(now);
        }
        if let (Some(h), RecState::Recording { confirmed: true, .. }) = (&mut self.hud, self.state)
            && !self.mic_warned
            && !self.mic_opening
        {
            h.level(f32::from_bits(self.level.load(Ordering::Relaxed)));
        }
        if let Some(h) = &mut self.hud {
            h.tick();
        }
        if self.rec_phase == RecPhase::Recording
            && let Some(p) = &self.panel
        {
            let lvl = f32::from_bits(self.rec_level.load(Ordering::Relaxed));
            p.call("level", &[format!("{lvl:.4}")]);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let mut wake = self.fnk.deadline();
        let probe = self.hud.as_ref().and_then(|h| h.next_probe());
        for t in [self.hud_until, self.ax_check, probe, Some(self.health_at), self.main_poll].into_iter().flatten() {
            wake = Some(wake.map_or(t, |w| w.min(t)));
        }
        let metering = (self.rec_phase == RecPhase::Recording && self.panel.as_ref().is_some_and(|p| p.visible))
            || (self.hud.is_some() && matches!(self.state, RecState::Recording { confirmed: true, .. }))
            || self.hud.as_ref().is_some_and(|h| h.animating());
        if metering {
            let m = Instant::now() + METER_TICK;
            wake = Some(wake.map_or(m, |w| w.min(m)));
        }
        wake
    }

    /// Vérification de santé, toutes les 2 s. Chacun de ces cas rendait la touche muette sans
    /// rien laisser dans le journal :
    /// - boucle principale en retard (Mac saturé : mémoire, swap) ;
    /// - écoute du clavier coupée par macOS sans que l'avis de coupure soit arrivé ;
    /// - saisie sécurisée de macOS (champ de mot de passe, terminal) : les touches ne sont plus
    ///   transmises aux écoutes clavier.
    fn health(&mut self, now: Instant) {
        let late = now.saturating_duration_since(self.health_at);
        if late >= LOOP_LAG_LOG {
            eprintln!("boucle principale en retard de {} ms (Mac saturé ?)", late.as_millis());
        }
        self.health_at = now + HEALTH_TICK;
        if self.trigger.is_none() {
            return;
        }
        if keytap::reenable_if_disabled() {
            eprintln!("écoute du clavier trouvée coupée (macOS) : réactivée");
        }
        let secure = keytap::secure_input();
        if secure != self.secure_input {
            self.secure_input = secure;
            let key = self.trigger_label().to_string();
            if secure {
                // `ioreg` prend ~100 ms : hors de la boucle d'événements
                std::thread::spawn(move || {
                    let owner = keytap::secure_input_owner()
                        .map(|(pid, name)| format!(" par {name} (pid {pid})"))
                        .unwrap_or_default();
                    eprintln!(
                        "saisie sécurisée de macOS activée{owner} : {key} peut rester sans effet tant qu'elle dure"
                    );
                });
            } else {
                eprintln!("saisie sécurisée de macOS terminée");
            }
            self.refresh_status();
        }
    }

    /// Ligne d'état du menu.
    fn refresh_status(&self) {
        let Some(t) = &self.tray else { return };
        let text = if self.setup_needed {
            "Configuration requise : ouvrez vocscript".to_string()
        } else if let Some(e) = &self.engine_error {
            format!("Modèle indisponible : {}", crate::truncate(e, 60))
        } else if !self.ready {
            "Chargement du modèle…".to_string()
        } else if self.secure_input {
            format!("Saisie sécurisée active : {} peut ne pas répondre", self.trigger_label())
        } else {
            format!("Prêt — {}", self.model_name)
        };
        t.status.set_text(text);
    }

    /// L'Accessibilité vient d'être accordée : la touche Fn ne passe en mode complet (absorber
    /// Fn+Espace, coller avec ⌘V) qu'avec un nouveau tap clavier, donc on redémarre — seulement
    /// au repos, et seulement sous l'agent de connexion qui nous relance aussitôt.
    fn on_accessibility_check(&mut self) {
        if !accessibility_trusted() {
            return;
        }
        let idle =
            self.state == RecState::Idle && !self.busy && matches!(self.rec_phase, RecPhase::Hidden | RecPhase::Done);
        if !idle {
            return; // on réessaie au prochain passage
        }
        self.ax_check = None;
        eprintln!("Accessibilité accordée : relance pour activer la touche Fn complète");
        // la fenêtre rouvre la page où l'on était (assistant de bienvenue compris)
        let page = if self.main_win.is_some() { self.main_page.clone() } else { String::new() };
        self.request_relaunch(&page);
    }

    /// Demande une relance de vocscript (nouvelle autorisation, réglage qui ne s'applique pas à
    /// chaud). Faite dès que rien n'est en cours : ni prise, ni transcription, ni enregistrement.
    fn request_relaunch(&mut self, page: &str) {
        self.relaunch = Some(page.to_string());
        if let (Some(v), Some(t)) = (crate::update::installed(), &self.tray) {
            t.updates.set_text(format!("Version {v} installée : relance en attente"));
        }
        self.try_relaunch();
    }

    /// Conversation écoutée pas encore déposée (parole, transcription ou dépôt en cours).
    fn listen_busy(&self) -> bool {
        self.listen.as_ref().is_some_and(|h| h.busy())
    }

    fn try_relaunch(&mut self) {
        let Some(page) = self.relaunch.clone() else { return };
        let idle = self.state == RecState::Idle
            && !self.busy
            && self.rec_finishing.is_empty()
            && matches!(self.rec_phase, RecPhase::Hidden | RecPhase::Done);
        // Conversation écoutée en cours : la relance attend son dépôt. L'arrêt de l'écoute la
        // dépose aussi, mais pas au-delà de 45 s : un compte rendu lent la faisait perdre.
        let listening = self.listen_busy();
        if idle && listening && !self.quit && !self.relaunch_wait_logged {
            self.relaunch_wait_logged = true;
            eprintln!("relance différée : conversation écoutée en cours, relance après son dépôt");
            self.push_state();
        }
        if !idle || listening || self.quit {
            return;
        }
        self.relaunch = None;
        self.relaunch_wait_logged = false;
        // Page à rouvrir au prochain démarrage (lue puis effacée par `init`).
        let _ = std::fs::write(crate::config::base_dir().join("open-on-start"), &page);
        if std::env::var("XPC_SERVICE_NAME").as_deref() == Ok(crate::config::BUNDLE_ID) {
            // agent de connexion : launchd nous relance aussitôt
            eprintln!("relance (agent de connexion)");
            self.quit_gracefully();
            self.exit_code = EXIT_RESTART;
            return;
        }
        match relauncher() {
            Ok(()) => {
                eprintln!("relance de vocscript");
                self.quit_gracefully();
            }
            Err(e) => {
                eprintln!("relance impossible : {e:#}");
                notify("vocscript", "relancez vocscript pour appliquer le changement");
            }
        }
    }

    // --- mises à jour (recherche automatique, une fois par jour) --------------

    /// Lance la recherche dans un fil de fond. Le réglage est relu juste avant : le couper dans la
    /// fenêtre s'applique sans relance.
    fn update_check_start(&mut self) {
        let now = crate::update::unix_now();
        let on = Config::load().map(|c| c.general.check_updates).unwrap_or(self.cfg.general.check_updates);
        if !on {
            self.update_next = now + 3600;
            return;
        }
        // échéance écrite avant la requête : un plantage ou une relance ne la refait pas aussitôt
        let mut st = crate::update::auto_state(now);
        st.next_at = now + crate::update::RETRY_S;
        crate::update::save_auto_state(&st);
        self.update_next = st.next_at;
        self.update_checking = true;
        let p = self.proxy.clone();
        std::thread::spawn(move || {
            let r = crate::update::auto_latest().map_err(|e| format!("{e:#}"));
            let _ = p.send_event(UserEvent::UpdateChecked(r));
        });
    }

    fn on_update_checked(&mut self, r: Result<String, String>) {
        self.update_checking = false;
        let latest = match r {
            Ok(v) => v,
            Err(e) => {
                // l'échéance du nouvel essai est déjà écrite
                eprintln!("mises à jour : recherche impossible ({e}), nouvel essai dans 3 h");
                return;
            }
        };
        let now = crate::update::unix_now();
        let cur = env!("CARGO_PKG_VERSION");
        let mut st = crate::update::auto_state(now);
        st.next_at = now + crate::update::DAY_S;
        self.update_next = st.next_at;
        if !crate::update::newer(&latest, cur) {
            eprintln!("mises à jour : vocscript est à jour ({cur})");
            crate::update::save_auto_state(&st);
            return;
        }
        let installed = crate::update::installed();
        eprintln!("mises à jour : version {latest} disponible (installée : {cur})");
        // une notification par version ; le menu, lui, la propose jusqu'à l'installation
        if crate::update::to_notify(&latest, cur, &st.notified, installed.as_deref()) {
            notify(
                "vocscript — mise à jour disponible",
                &format!(
                    "Version {latest} (vous avez {cur}). Pour l'installer : icône vocscript de la barre des menus."
                ),
            );
            st.notified = latest.clone();
        }
        crate::update::save_auto_state(&st);
        if installed.as_deref() != Some(latest.as_str())
            && let Some(t) = &self.tray
        {
            t.updates.set_text(format!("Installer la version {latest}…"));
        }
        self.update_available = Some(latest);
        self.push_state();
    }

    // --- mode Enregistrement --------------------------------------------------

    fn record_toggle(&mut self) {
        // Second appui dans la seconde qui suit la fin d'un enregistrement : c'est un double appui
        // (ou un Mac lent), pas une demande de nouvel enregistrement. Sans cette garde, il lançait
        // un enregistrement fantôme, transcrit puis envoyé au compte rendu.
        if !matches!(self.rec_phase, RecPhase::Recording | RecPhase::Paused)
            && self.rec_stopped_at.is_some_and(|t| t.elapsed() < REC_RESTART_GUARD)
        {
            eprintln!("enregistrement : second appui juste après l'arrêt, ignoré");
            if self.rec_phase != RecPhase::Hidden
                && let Some(p) = &mut self.panel
            {
                p.show();
            }
            return;
        }
        match self.rec_phase {
            RecPhase::Hidden => self.record_start(),
            // Panneau masqué (œil barré) : le raccourci le réaffiche sans arrêter la réunion ;
            // un second appui, panneau visible, termine.
            RecPhase::Recording | RecPhase::Paused if self.panel.as_ref().is_some_and(|p| !p.visible) => {
                if let Some(p) = &mut self.panel {
                    p.show();
                }
            }
            RecPhase::Recording | RecPhase::Paused => self.record_stop(),
            RecPhase::Done => self.record_start(),
            // L'enregistrement précédent est encore en transcription : il se termine en
            // arrière-plan (notification à la fin) et un nouvel enregistrement démarre tout de
            // suite. Avant, il fallait attendre la fin pour enchaîner deux réunions.
            RecPhase::Busy => self.record_start(),
        }
    }

    /// Dit au panneau combien d'enregistrements précédents sont encore en cours de traitement.
    fn sync_pending(&self) {
        let n = self.rec_finishing.iter().filter(|s| **s != self.rec_session).count();
        if let Some(p) = &self.panel {
            p.call("pending", &[n.to_string()]);
        }
    }

    fn record_start(&mut self) {
        if self.panel.is_none() {
            return;
        }
        if self.rec_phase == RecPhase::Busy {
            eprintln!("enregistrement précédent encore en traitement : il se termine en arrière-plan");
        }
        self.rec_session += 1;
        self.rec_result = None;
        let _ = self.audio_tx.send(AudioCmd::RecStart(self.rec_session));
        self.rec_phase = RecPhase::Recording;
        self.sound("Tink");
        let label = self.record_label.clone().unwrap_or_default();
        let sys = self.cfg.recorder.system_audio.trim().to_string();
        let discreet = self.cfg.recorder.discreet;
        if let Some(p) = &mut self.panel {
            if !p.visible {
                p.set_compact(discreet); // « Nouveau » depuis le panneau garde la mise en page en cours
            }
            p.show();
            p.call("start", &[RecPanel::arg(&label), RecPanel::arg(&sys)]);
        }
        self.sync_pending();
    }

    fn record_pause(&mut self, pause: bool) {
        if !matches!(self.rec_phase, RecPhase::Recording | RecPhase::Paused) {
            return;
        }
        let _ = self.audio_tx.send(AudioCmd::RecPause(pause));
        self.rec_phase = if pause { RecPhase::Paused } else { RecPhase::Recording };
        if let Some(p) = &self.panel {
            p.call("paused", &[pause.to_string()]);
        }
    }

    fn record_stop(&mut self) {
        if !matches!(self.rec_phase, RecPhase::Recording | RecPhase::Paused) {
            return;
        }
        let _ = self.audio_tx.send(AudioCmd::RecStop);
        self.rec_phase = RecPhase::Busy;
        self.rec_finishing.push(self.rec_session);
        self.rec_stopped_at = Some(Instant::now());
        self.sound("Pop");
        if let Some(p) = &self.panel {
            p.call("busy", &["-1".into()]);
        }
        // Essai caché : VOCSCRIPT_TEST_DELETE_MS=n simule un clic sur la poubelle n ms après la fin
        // de l'enregistrement (démon de test isolé, sans cliquer sur l'écran de l'utilisateur).
        // VOCSCRIPT_TEST_DELETE_ONLY=k : seulement à la k-ième fin d'enregistrement de ce processus.
        static STOPS: AtomicU32 = AtomicU32::new(0);
        let nth = STOPS.fetch_add(1, Ordering::SeqCst) + 1;
        let only = std::env::var("VOCSCRIPT_TEST_DELETE_ONLY").ok().and_then(|v| v.parse::<u32>().ok());
        if let Some(ms) = std::env::var("VOCSCRIPT_TEST_DELETE_MS").ok().and_then(|v| v.parse::<u64>().ok())
            && only.is_none_or(|k| k == nth)
        {
            let p = self.proxy.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                let _ = p.send_event(UserEvent::Ui(r#"{"cmd":"delete"}"#.into()));
            });
        }
    }

    fn record_close(&mut self, discard: bool) {
        if discard && matches!(self.rec_phase, RecPhase::Recording | RecPhase::Paused) {
            let _ = self.audio_tx.send(AudioCmd::RecCancel);
            self.rec_session += 1;
            self.rec_phase = RecPhase::Hidden;
            self.sound("Funk");
        } else if matches!(self.rec_phase, RecPhase::Done) {
            self.rec_phase = RecPhase::Hidden;
        }
        // en cours de transcription : le panneau se cache, le résultat sera notifié
        if let Some(p) = &mut self.panel {
            p.hide();
        }
    }

    /// Supprime l'enregistrement qui vient d'être fait (essai) : dépôt, audio, exports, historique.
    /// Pendant la transcription, la suppression a lieu dès qu'elle se termine.
    fn record_delete(&mut self) {
        match self.rec_phase {
            RecPhase::Recording | RecPhase::Paused => {
                self.record_close(true);
                return;
            }
            RecPhase::Busy => {
                self.rec_discard.mark(self.rec_session);
                self.rec_finishing.retain(|s| *s != self.rec_session);
                // Nouvelle session : la progression de celle qui est jetée (transcription, « Compte
                // rendu (LLM)… ») ne doit plus atteindre le panneau. Avant, elle le faisait revenir
                // de « Supprimé » à la pastille avec sa poubelle, en boucle.
                self.rec_session += 1;
                self.rec_phase = RecPhase::Hidden;
                eprintln!("enregistrement supprimé (traitement arrêté à la prochaine étape)");
            }
            RecPhase::Done | RecPhase::Hidden => {
                // Sans résultat (déjà supprimé) : rien à effacer, mais le panneau confirme et se
                // ferme quand même, au lieu de rester affiché sans que la poubelle ne fasse rien.
                if let Some(r) = self.rec_result.take() {
                    self.forget(&r);
                    if self.last_text == r.summary.as_deref().unwrap_or(&r.text) {
                        self.last_text.clear();
                        if let Some(t) = &self.tray {
                            t.last.set_enabled(false);
                            t.last.set_text("Copier la dernière dictée");
                        }
                    }
                }
                self.rec_phase = RecPhase::Hidden;
            }
        }
        self.sound("Funk");
        if let Some(p) = &self.panel {
            p.call("deleted", &[]); // la page affiche « Supprimé » puis demande la fermeture
        }
    }

    fn forget(&self, r: &RecResult) {
        match crate::depot::forget(&self.cfg, r.txt.as_deref(), Some(&r.dir), r.id) {
            Ok(f) => {
                let what: Vec<String> =
                    [&f.depot, &f.dir].into_iter().flatten().map(|p| crate::depot::tilde(p)).collect();
                eprintln!("supprimé : {}", if what.is_empty() { "rien sur le disque".into() } else { what.join(", ") });
            }
            Err(e) => {
                eprintln!("suppression : {e:#}");
                notify("vocscript — suppression incomplète", &format!("{e:#}"));
            }
        }
    }

    fn remember(&mut self, text: &str) {
        self.last_text = text.to_string();
        if let Some(t) = &self.tray {
            t.last.set_enabled(true);
            let preview = crate::truncate(&text.replace('\n', " "), 40);
            t.last.set_text(format!("Copier : « {preview} »"));
        }
        // essai de dictée de l'assistant de premier lancement
        self.main_call("dictated", &serde_json::json!({ "text": text }));
    }

    fn on_ui(&mut self, msg: &str) {
        let v: serde_json::Value = serde_json::from_str(msg).unwrap_or_default();
        match v["cmd"].as_str().unwrap_or("") {
            "pause" => self.record_pause(true),
            "resume" => self.record_pause(false),
            "stop" => self.record_stop(),
            "cancel" => self.record_close(true),
            "close" => self.record_close(false),
            // Masque le panneau sans rien arrêter ; Fn+Espace le réaffiche (puis, visible, termine).
            "hide" => {
                if let Some(p) = &mut self.panel {
                    p.hide();
                }
                if self.rec_phase == RecPhase::Done {
                    self.rec_phase = RecPhase::Hidden;
                }
            }
            "delete" => self.record_delete(),
            "new" => self.record_start(),
            "drag" => {
                if let Some(p) = &self.panel {
                    p.drag();
                }
            }
            "expand" | "compact" => {
                if let Some(p) = &mut self.panel {
                    p.set_compact(v["cmd"] == "compact");
                }
            }
            "shadow" => {
                if let Some(p) = &self.panel {
                    p.refresh_shadow();
                }
            }
            "copy" => {
                let text = v["text"].as_str().unwrap_or("").to_string();
                if !text.trim().is_empty()
                    && let Ok(mut cb) = arboard::Clipboard::new()
                {
                    let _ = cb.set_text(text);
                }
            }
            "open" => {
                if let Some(r) = &self.rec_result {
                    let target = r.html.clone().unwrap_or_else(|| r.dir.clone());
                    let _ = std::process::Command::new("open").arg(target).spawn();
                }
            }
            "folder" => {
                // Le .txt du dépôt sélectionné dans le Finder, sinon le dossier de l'enregistrement.
                if let Some(txt) = self.rec_result.as_ref().and_then(|r| r.txt.clone()).filter(|p| p.exists()) {
                    let _ = std::process::Command::new("open").arg("-R").arg(txt).spawn();
                } else {
                    let dir =
                        self.rec_result.as_ref().map(|r| r.dir.clone()).unwrap_or_else(|| self.cfg.recorder.dir());
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("open").arg(dir).spawn();
                }
            }
            _ => {}
        }
    }

    // --- événements -----------------------------------------------------------

    fn on_event(&mut self, elwt: &Target, ev: UserEvent) {
        match ev {
            UserEvent::Key(k) => self.on_key(elwt, k),
            UserEvent::Ui(m) => self.on_ui(&m),
            UserEvent::MainUi(m) => self.on_main_ui(elwt, &m),
            UserEvent::Hotkey(e) => self.on_hotkey(elwt, e),
            UserEvent::Menu(m) => self.on_menu(elwt, m),
            UserEvent::Listen(e) => self.on_listen(e),
            UserEvent::UpdateChecked(r) => self.on_update_checked(r),
            UserEvent::SetupNeeded => {
                self.setup_needed = true;
                self.refresh_status();
                self.open_main(elwt, "bienvenue");
                self.push_state();
            }
            UserEvent::EngineReady(name) => {
                self.setup_needed = false;
                self.ready = true;
                eprintln!("prêt ({name})");
                // Essai caché : VOCSCRIPT_TEST_TAKE_MS=n lance une prise de dictée de n ms dès que le
                // modèle est prêt (démon de test isolé, sans touche Fn simulée).
                // Essai caché : VOCSCRIPT_TEST_KEYS="d0,u100,d250,u350" rejoue des appuis (d) et
                // relâchements (u) de la touche de déclenchement, aux instants donnés en ms, 1 s
                // après « prêt ». Rien n'est envoyé au système : seuls l'automate, la bulle et le
                // journal du démon de test sont exercés.
                if let Ok(script) = std::env::var("VOCSCRIPT_TEST_KEYS") {
                    let steps: Vec<(bool, u64)> = script
                        .split(',')
                        .filter_map(|t| {
                            let t = t.trim();
                            let ms = t.get(1..)?.parse().ok()?;
                            Some((t.starts_with('d'), ms))
                        })
                        .collect();
                    let p = self.proxy.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(1000));
                        let t0 = Instant::now();
                        for (down, ms) in steps {
                            std::thread::sleep(Duration::from_millis(ms).saturating_sub(t0.elapsed()));
                            let at = Instant::now();
                            let ev = if down { KeyEvent::TriggerDown(at) } else { KeyEvent::TriggerUp(at) };
                            let _ = p.send_event(UserEvent::Key(ev));
                        }
                    });
                }
                if let Some(ms) = std::env::var("VOCSCRIPT_TEST_TAKE_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
                    let p = self.proxy.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(4000));
                        let _ = p.send_event(UserEvent::TestTake(true));
                        std::thread::sleep(Duration::from_millis(ms));
                        let _ = p.send_event(UserEvent::TestTake(false));
                    });
                }
                self.model_name = name.clone();
                self.refresh_status();
                // L'icône de la barre des menus peut être cachée par l'encoche : on signale le
                // démarrage par la bulle d'état.
                let mut label = "vocscript prêt".to_string();
                match (self.trigger, self.hotkey.is_some()) {
                    (Some(t), _) => label.push_str(&format!(" · {} : dicter", t.label)),
                    (None, true) => label.push_str(&format!(" · {} : dicter", self.hk_label)),
                    _ => {}
                }
                if let Some(r) = &self.record_label {
                    label.push_str(&format!(" · {r} : enregistrer"));
                }
                if self.state == RecState::Idle
                    && let Some(h) = &mut self.hud
                {
                    h.show(elwt, "ok", &label);
                    self.hud_until = Some(Instant::now() + Duration::from_millis(3500));
                }
            }
            UserEvent::Busy(b) => {
                self.busy = b;
                if !b && self.hud_busy && self.state == RecState::Idle {
                    self.hud_hide();
                }
            }
            UserEvent::Learned(msg) => {
                eprintln!("dictionnaire : correction apprise");
                self.sound("Tink");
                if self.state == RecState::Idle
                    && !self.hud_busy
                    && let Some(h) = &mut self.hud
                {
                    h.show(elwt, "ok", &msg);
                    self.hud_until = Some(Instant::now() + Duration::from_millis(4500));
                } else {
                    notify("vocscript", &msg);
                }
            }
            UserEvent::Done(text) => {
                self.remember(&text);
                if self.hud_busy && self.state == RecState::Idle {
                    self.hud_hide();
                }
            }
            UserEvent::TestTake(true) => {
                if self.state == RecState::Idle {
                    self.start(elwt, Kind::Dictation, Trigger::Key, true);
                }
            }
            UserEvent::TestTake(false) => self.stop(elwt),
            UserEvent::Dropped(msg) => {
                // La bulle « Transcription… » devient le motif ; Busy(false) qui suit ne la cache
                // plus (hud_busy à faux), la minuterie s'en charge.
                self.hud_warn(elwt, &msg);
            }
            UserEvent::Error(msg) => {
                eprintln!("erreur : {msg}");
                if let Some(t) = &self.tray {
                    t.status.set_text(format!("Erreur : {}", crate::truncate(&msg, 60)));
                }
                // À l'écran aussi : la ligne d'état du menu ne se voit que menu ouvert.
                self.hud_warn(elwt, &crate::truncate(&msg, 70));
            }
            UserEvent::MicFailed(msg) => {
                eprintln!("erreur : micro : {msg}");
                self.escape(false);
                self.state = RecState::Idle;
                self.fnk.reset();
                self.sound("Basso");
                if let Some(t) = &self.tray {
                    t.status.set_text(format!("Micro indisponible : {}", crate::truncate(&msg, 60)));
                }
                self.hud_warn(elwt, &format!("Micro indisponible : {}", crate::truncate(&msg, 52)));
            }
            UserEvent::EngineFailed(msg) => {
                eprintln!("erreur : modèle : {msg}");
                self.engine_error = Some(msg.clone());
                self.refresh_status();
                notify("vocscript — modèle indisponible", &msg);
                self.hud_warn(elwt, &format!("Modèle indisponible : {}", crate::truncate(&msg, 48)));
            }
            UserEvent::AutoStopped => {
                let limit = limit_label(self.cfg.dictation.max_duration_s);
                eprintln!("prise arrêtée : durée maximale atteinte ({limit}) → transcription");
                self.escape(false);
                self.state = RecState::Idle;
                self.fnk.reset();
                self.limit_left = None;
                // Sans alerte, la suite était dictée dans le vide : on croyait la prise en cours.
                self.sound("Basso");
                notify(
                    "vocscript — dictée arrêtée",
                    &format!(
                        "Limite de {limit} atteinte : la suite n'est plus captée. Le texte dicté jusque-là arrive."
                    ),
                );
                if let Some(h) = &mut self.hud {
                    h.show(elwt, "busy", &format!("Limite de {limit} atteinte · transcription…"));
                    self.hud_busy = true;
                }
            }
            UserEvent::RecMic { session, silent, from_start } => {
                if session != self.rec_session {
                    return;
                }
                match &silent {
                    Some(msg) => {
                        eprintln!("enregistrement : {msg}");
                        if from_start {
                            // Rien n'a encore été capté : sans alerte, c'est une réunion entière
                            // de silence qui serait enregistrée derrière un vu-mètre plat.
                            self.sound("Basso");
                            notify("vocscript — le micro n'envoie aucun son", msg);
                        }
                    }
                    None => eprintln!("enregistrement : le micro livre de nouveau du son"),
                }
                if let Some(p) = &self.panel {
                    p.call("mic", &[RecPanel::arg(silent.as_deref().unwrap_or(""))]);
                }
            }
            UserEvent::RecordToggle => self.record_toggle(),
            UserEvent::Quit => self.quit_gracefully(),
            UserEvent::RecStarted { session, warning } => {
                if session == self.rec_session
                    && let Some(w) = warning
                {
                    notify("vocscript — enregistrement", &w);
                }
            }
            UserEvent::RecLive { session, items } => {
                if session == self.rec_session
                    && let Some(p) = &self.panel
                {
                    let json = serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
                    p.call("live", &[json]);
                }
            }
            UserEvent::RecProgress { session, pct } => {
                if session == self.rec_session
                    && let Some(p) = &self.panel
                {
                    p.call("busy", &[pct.to_string()]);
                }
            }
            UserEvent::RecAutoStopped { session } => {
                if session == self.rec_session {
                    self.rec_phase = RecPhase::Busy;
                    self.rec_finishing.push(session);
                    notify("vocscript", "durée maximale d'enregistrement atteinte : transcription en cours");
                    if let Some(p) = &self.panel {
                        p.call("busy", &["-1".into()]);
                    }
                }
            }
            UserEvent::RecDone { session, result } => {
                // supprimé après la dernière vérification du fil de publication
                if self.rec_discard.take(session) {
                    self.forget(&result);
                    return;
                }
                self.rec_finishing.retain(|s| *s != session);
                // Confirmation durable même sans regarder l'écran : son + notification (elle reste dans
                // le Centre de notifications), que la pastille soit visible ou non.
                let secs = result.duration.max(0.0).round() as u64;
                let len =
                    if secs >= 60 { format!("{} min {:02} s", secs / 60, secs % 60) } else { format!("{secs} s") };
                let (head, place) = match result.txt.as_ref().and_then(|p| p.file_name()) {
                    Some(name) => ("vocscript — ajouté au dépôt", name.to_string_lossy().into_owned()),
                    None => ("vocscript — transcription terminée", crate::depot::tilde(&result.dir)),
                };
                notify(head, &format!("{} ({len}) → {place}", result.title));
                // Pas de carillon pendant qu'un autre enregistrement tourne : le micro le capterait.
                if !matches!(self.rec_phase, RecPhase::Recording | RecPhase::Paused) {
                    self.sound("Glass");
                }
                self.remember(result.summary.as_deref().unwrap_or(&result.text));
                if session != self.rec_session {
                    // Enregistrement précédent, fini en arrière-plan pendant qu'un autre occupe le
                    // panneau : annoncé (ci-dessus), sans toucher au panneau ni à son résultat.
                    eprintln!("enregistrement précédent terminé en arrière-plan ({len})");
                    self.sync_pending();
                    return;
                }
                let json = serde_json::to_string(&result).unwrap_or_else(|_| "{}".into());
                let hidden = !self.panel.as_ref().is_some_and(|p| p.visible);
                self.rec_result = Some(result);
                self.rec_phase = if hidden { RecPhase::Hidden } else { RecPhase::Done };
                if let Some(p) = &self.panel {
                    p.call("done", &[json]);
                }
            }
            UserEvent::RecError { session, msg, dir } => {
                if self.rec_discard.take(session) {
                    forget_dir(&self.cfg, dir.as_deref());
                    return;
                }
                self.rec_finishing.retain(|s| *s != session);
                eprintln!("enregistrement : {}", msg.replace("\n\n", " — "));
                if session != self.rec_session {
                    // Enregistrement précédent : son panneau a été repris par le suivant, l'échec
                    // est donc notifié (l'audio est conservé, le message dit où).
                    notify("vocscript — transcription échouée", &msg.replace("\n\n", " — "));
                    self.sync_pending();
                    return;
                }
                self.rec_phase = RecPhase::Done;
                if let Some(p) = &mut self.panel {
                    p.set_compact(false);
                    p.show();
                    p.call("error", &[RecPanel::arg(&msg)]);
                }
            }
        }
    }

    fn on_hotkey(&mut self, elwt: &Target, e: GlobalHotKeyEvent) {
        if e.id == self.escape.id() {
            if e.state == HotKeyState::Pressed && matches!(self.state, RecState::Recording { .. }) {
                self.cancel(true);
                self.fnk.reset();
                eprintln!("dictée annulée");
            }
            return;
        }
        if self.record_hotkey.is_some_and(|h| h.id() == e.id) {
            if e.state == HotKeyState::Pressed {
                self.record_toggle();
            }
            return;
        }
        let kind = if self.hotkey.is_some_and(|h| h.id() == e.id) {
            Kind::Dictation
        } else if self.cmd_hotkey.is_some_and(|h| h.id() == e.id) {
            Kind::Command
        } else {
            return;
        };
        match (e.state, self.state) {
            (HotKeyState::Pressed, RecState::Idle) => match self.engine_error.clone() {
                Some(why) => self.hud_warn(elwt, &format!("Modèle indisponible : {}", crate::truncate(&why, 48))),
                None => self.start(elwt, kind, Trigger::Hotkey, true),
            },
            (HotKeyState::Pressed, RecState::Recording { latched: true, .. }) => {
                self.stop(elwt);
                self.fnk.reset();
            }
            (
                HotKeyState::Released,
                RecState::Recording { trigger: Trigger::Hotkey, pressed_at, latched: false, .. },
            ) => {
                if self.cfg.dictation.mode == "auto" && pressed_at.elapsed() < Duration::from_millis(400) {
                    // appui bref : mode mains libres jusqu'au prochain appui
                    if let RecState::Recording { latched, .. } = &mut self.state {
                        *latched = true;
                    }
                    self.hud_refresh(elwt);
                } else {
                    self.stop(elwt);
                }
            }
            _ => {}
        }
    }

    /// « Quitter vocscript » ou SIGTERM : la conversation écoutée est transcrite et déposée avant.
    fn quit_gracefully(&mut self) {
        eprintln!("arrêt demandé (menu Quitter ou SIGTERM)");
        if !self.rec_finishing.is_empty() {
            let dir = crate::depot::tilde(&self.cfg.recorder.dir());
            eprintln!(
                "arrêt pendant le traitement de {} enregistrement(s) : audio conservé dans {dir}, à reprendre avec `vocscript transcribe <fichier> --depot`",
                self.rec_finishing.len()
            );
            notify(
                "vocscript — transcription interrompue",
                &format!("audio conservé dans {dir} : « vocscript transcribe <fichier> --depot » pour la reprendre"),
            );
        }
        super::learn::cancel();
        let _ = self.audio_tx.send(AudioCmd::Quit);
        if let Some(h) = self.listen.take() {
            eprintln!("écoute continue : dépôt de la conversation en cours…");
            if !h.stop_and_wait(Duration::from_secs(45)) {
                eprintln!("écoute continue : dépôt inachevé, conversation perdue");
            }
        }
        self.quit = true;
    }

    fn on_menu(&mut self, elwt: &Target, m: MenuEvent) {
        if let Some(am) = &self.app_menu {
            if m.id == am.quit {
                return self.quit_gracefully();
            } else if m.id == am.settings {
                return self.open_main(elwt, "reglages");
            } else if m.id == am.about {
                return self.open_main(elwt, "apropos");
            } else if m.id == am.updates {
                return self.open_main(elwt, "apropos/maj");
            } else if m.id == am.close {
                return self.close_main(elwt);
            }
        }
        let Some(t) = &self.tray else { return };
        if m.id == t.quit_id {
            self.quit_gracefully();
        } else if m.id == t.listen.id() {
            self.listen_toggle();
        } else if t.record_id.as_ref() == Some(&m.id) {
            self.record_toggle();
        } else if m.id == t.copy_last_id {
            if let Ok(mut cb) = arboard::Clipboard::new() {
                let _ = cb.set_text(self.last_text.clone());
            }
        } else if m.id == t.open_main_id {
            self.open_main(elwt, "");
        } else if m.id == t.settings_id {
            self.open_main(elwt, "reglages");
        } else if m.id == *t.updates.id() {
            self.open_main(elwt, "apropos/maj");
        } else if let Some((name, _)) = t.profiles.iter().find(|(_, item)| item.id() == &m.id) {
            let name = name.clone();
            *lock(&self.profile) = name.clone();
            for (n, item) in &t.profiles {
                item.set_checked(n == &name);
            }
            eprintln!("profil : {name}");
        }
    }

    // --- fenêtre principale -------------------------------------------------------

    /// Ouvre (ou ramène) la fenêtre principale sur `page`. L'app passe en mode normal (Dock,
    /// menus) le temps que la fenêtre est ouverte.
    fn open_main(&mut self, elwt: &Target, page: &str) {
        if let Some(w) = &self.main_win {
            if let Some(pid) = super::mainwin::frontmost_pid() {
                self.main_prev_app = Some(pid);
            }
            super::mainwin::set_regular(elwt, true);
            w.show(page);
            return;
        }
        if self.main_url.is_none() {
            match crate::hub::spawn_embedded(self.cfg.clone()) {
                Ok(u) => {
                    // essai caché : l'adresse (avec la clé) n'est journalisée qu'à la demande
                    if std::env::var_os("VOCSCRIPT_DEBUG_HUB").is_some() {
                        eprintln!("hub intégré : {u}");
                    }
                    self.main_url = Some(u);
                }
                Err(e) => {
                    eprintln!("fenêtre principale : hub intégré indisponible : {e:#}");
                    notify("vocscript", &format!("fenêtre indisponible : {e:#}"));
                    return;
                }
            }
        }
        if self.app_menu.is_none() {
            match AppMenu::install() {
                Ok(m) => self.app_menu = Some(m),
                Err(e) => eprintln!("barre de menus de l'app indisponible : {e:#}"),
            }
        }
        let url = self.main_url.clone().unwrap_or_default();
        let p = self.proxy.clone();
        self.main_prev_app = super::mainwin::frontmost_pid();
        super::mainwin::set_regular(elwt, true);
        match MainWindow::new(elwt, &url, page, move |m| {
            let _ = p.send_event(UserEvent::MainUi(m));
        }) {
            Ok(w) => {
                w.show("");
                self.main_win = Some(w);
                self.main_poll = Some(Instant::now() + MAIN_POLL);
                eprintln!("fenêtre principale ouverte");
            }
            Err(e) => {
                super::mainwin::set_regular(elwt, false);
                eprintln!("fenêtre principale : {e:#}");
                notify("vocscript", &format!("fenêtre indisponible : {e:#}"));
            }
        }
    }

    /// Appelle `vsNative.<fun>(arg)` dans la fenêtre principale si elle est ouverte.
    fn main_call(&self, fun: &str, arg: &serde_json::Value) {
        if let Some(w) = &self.main_win {
            w.call(fun, arg);
        }
    }

    /// Envoie l'état (autorisations, modèle, lancement) à la fenêtre principale.
    fn push_state(&mut self) {
        if self.main_win.is_none() {
            return;
        }
        let wait = self.relaunch.as_ref().map(|_| if self.listen_busy() { "listen" } else { "busy" });
        let st = super::system::state(
            self.trigger.map(|t| t.label),
            self.setup_needed,
            self.ready,
            &self.model_name,
            wait,
            self.update_available.as_deref(),
        );
        self.main_call("state", &st);
    }

    fn close_main(&mut self, elwt: &Target) {
        self.main_poll = None;
        if self.main_win.take().is_some() {
            if let Some(pid) = self.main_prev_app.take() {
                super::mainwin::activate_pid(pid);
            }
            super::mainwin::set_regular(elwt, false);
            eprintln!("fenêtre principale fermée");
        }
    }

    fn on_window(&mut self, elwt: &Target, id: tao::window::WindowId, ev: &WindowEvent) {
        if matches!(ev, WindowEvent::CloseRequested) && self.main_win.as_ref().is_some_and(|w| w.id() == id) {
            self.close_main(elwt);
        }
    }

    /// Messages de la page de la fenêtre principale : `{"cmd": "...", ...}`.
    fn on_main_ui(&mut self, elwt: &Target, m: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(m) else { return };
        let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        match cmd {
            "close" => self.close_main(elwt),
            "test_open" => self.open_main(elwt, ""),
            "state" => self.push_state(),
            "drag" => {
                if let Some(w) = &self.main_win {
                    w.drag();
                }
            }
            "route" => {
                self.main_page = v.get("page").and_then(|p| p.as_str()).unwrap_or("").chars().take(80).collect();
            }
            "setup_done" => {
                let _ = std::fs::write(crate::config::base_dir().join("setup-done"), env!("CARGO_PKG_VERSION"));
                let _ = std::fs::remove_file(crate::config::base_dir().join("setup-started"));
                self.first_run = false;
                eprintln!("assistant de premier lancement terminé");
            }
            "perm" => {
                match v.get("what").and_then(|w| w.as_str()).unwrap_or("") {
                    "mic" => {
                        if super::system::mic_status() == "undetermined" {
                            super::system::request_mic();
                        } else {
                            super::system::open_pane("mic");
                        }
                    }
                    "ax" => {
                        super::system::request_accessibility();
                        super::system::open_pane("ax");
                        // relance automatique dès que l'autorisation est donnée (voir tick)
                        self.ax_check.get_or_insert(Instant::now() + AX_POLL);
                    }
                    "input" => {
                        super::system::request_input_monitoring();
                        super::system::open_pane("input");
                    }
                    "keyboard" => super::system::open_pane("keyboard"),
                    _ => {}
                }
                self.main_poll = Some(Instant::now() + MAIN_POLL);
            }
            "login" => {
                let on = v.get("on").and_then(|o| o.as_bool()).unwrap_or(false);
                if let Err(e) = super::system::set_login(on) {
                    self.main_call("toast", &serde_json::json!({ "error": format!("{e:#}") }));
                }
                eprintln!("lancement à l'ouverture de session : {}", if on { "activé" } else { "désactivé" });
                self.push_state();
            }
            "relaunch" => {
                let page = v.get("page").and_then(|p| p.as_str()).unwrap_or("").to_string();
                self.request_relaunch(&page);
                self.push_state();
            }
            "settings" => {
                // réglages enregistrés par la page (API /api/settings) : ce qui ne s'applique pas
                // à chaud demande une relance, proposée par la page
                // (le fil de transcription garde sa copie : seul ce qui est lu ici change à chaud)
                if let Ok(c) = Config::load() {
                    self.cfg.dictation.tap_hint = c.dictation.tap_hint;
                    self.cfg.general.check_updates = c.general.check_updates;
                }
            }
            "open" => {
                // dossiers connus seulement : jamais un chemin fourni par la page
                let dir = match v.get("what").and_then(|w| w.as_str()).unwrap_or("") {
                    "recordings" => Some(self.cfg.recorder.dir()),
                    "depot" => self.cfg.recorder.depot_dir(),
                    "data" => Some(crate::config::base_dir()),
                    "models" => Some(crate::config::models_dir()),
                    "logs" => crate::logstamp::log_path().parent().map(|p| p.to_path_buf()),
                    _ => None,
                };
                if let Some(dir) = dir {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("open").arg(dir).spawn();
                }
            }
            "config" => {
                let p = crate::config::config_path();
                if !p.exists() {
                    if let Some(dir) = p.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(&p, crate::config::DEFAULT_CONFIG_TOML);
                }
                let _ = std::process::Command::new("open").arg("-t").arg(&p).spawn();
            }
            _ => eprintln!("fenêtre principale : commande inconnue « {cmd} »"),
        }
    }

    fn refresh_tray(&mut self) {
        let glyph = match self.state {
            RecState::Recording { kind: Kind::Command, confirmed: true, .. } => Glyph::Command,
            RecState::Recording { confirmed: true, .. } => Glyph::Dictating,
            _ if self.rec_phase == RecPhase::Recording => Glyph::Recording,
            _ if self.rec_phase == RecPhase::Paused => Glyph::Paused,
            _ if self.engine_error.is_some() || self.setup_needed => Glyph::Error,
            // transcription d'une dictée, ou enregistrement en cours de traitement (même en arrière-plan)
            _ if self.busy || !self.rec_finishing.is_empty() => Glyph::Busy,
            _ if !self.ready => Glyph::Loading,
            _ if self.listen.is_some() => Glyph::Listening,
            _ => Glyph::Idle,
        };
        self.listen_sync();
        if let Some(t) = &mut self.tray
            && t.glyph.is_some_and(|g| g != glyph)
            && trayicon::set(&t.icon, glyph)
        {
            t.glyph = Some(glyph);
        }
    }
}

/// Premier lancement à accueillir : aucun fichier de configuration (Mac neuf) et assistant jamais
/// terminé. Un utilisateur existant (config.toml présent) ne voit pas l'assistant.
fn first_run_pending() -> bool {
    let base = crate::config::base_dir();
    // « setup-started » : l'assistant a été ouvert puis quitté avant la fin (l'étape du modèle
    // écrit config.toml, qui ne suffit donc pas à dire que l'installation est finie)
    !base.join("setup-done").exists() && (base.join("setup-started").exists() || !crate::config::config_path().exists())
}

/// Relance l'app une fois ce processus terminé : un petit processus détaché attend notre fin
/// (le verrou d'instance unique doit être libéré) puis rouvre le bundle, ou le binaire hors app.
fn relauncher() -> Result<()> {
    let exe = std::env::current_exe()?;
    let pid = std::process::id();
    let target = exe
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(|app| {
            // dossier de données isolé (VOCSCRIPT_HOME) et journal gardés après la relance
            let env: String = ["VOCSCRIPT_HOME", "VOCSCRIPT_LOG", "VOCSCRIPT_DEBUG_HUB"]
                .iter()
                .filter_map(|k| std::env::var(k).ok().map(|v| format!(" --env {}", shell_quote(&format!("{k}={v}")))))
                .collect();
            format!("/usr/bin/open -n{env} {}", shell_quote(&app.to_string_lossy()))
        })
        .unwrap_or_else(|| format!("{} dictate >/dev/null 2>&1 &", shell_quote(&exe.to_string_lossy())));
    let script =
        format!("i=0; while kill -0 {pid} 2>/dev/null && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done; {target}");
    std::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("lancement du relanceur")?;
    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Verrou qui survit à un fil mort en le tenant (empoisonnement) : les données protégées ici
/// (nom de profil, tampons) restent valides, mieux vaut continuer que tout arrêter.
pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn running_app(fragment: &str) -> bool {
    std::process::Command::new("pgrep")
        .args(["-f", fragment])
        .output()
        .map(|o| o.status.success() && !o.stdout.is_empty())
        .unwrap_or(false)
}

/// Une seule instance du démon par dossier de données : deux démons se disputeraient la touche Fn
/// (app ouverte à la main alors que l'agent de connexion l'a déjà lancée). Le verrou tombe avec le
/// processus, même tué.
fn single_instance() -> Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let dir = crate::config::base_dir();
    std::fs::create_dir_all(&dir)?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("dictate.lock"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(None);
    }
    Ok(Some(f))
}

pub fn run(cfg: Config, args: DictateArgs) -> Result<()> {
    // Gardé ouvert jusqu'à la fin du processus (la boucle d'événements ne rend jamais la main).
    let Some(_instance) = single_instance()? else {
        eprintln!("vocscript dictée est déjà lancé : rien à faire.");
        notify("vocscript", "déjà lancé : Fn pour dicter, Fn+Espace pour enregistrer");
        return Ok(());
    };
    // Un réglage illisible (config.toml modifié à la main) ne doit jamais empêcher l'app de
    // démarrer : le raccourci est ignoré et la fenêtre des réglages s'ouvre pour le corriger.
    let bad_setting = std::cell::Cell::new(false);
    let opt_hotkey = |s: &str| -> Result<Option<HotKey>> {
        if s.trim().is_empty() || s.trim().eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        match parse_hotkey(s) {
            Ok(h) => Ok(Some(h)),
            Err(e) => {
                eprintln!("attention : {e:#} : raccourci ignoré");
                bad_setting.set(true);
                Ok(None)
            }
        }
    };
    let hk_str = args.hotkey.clone().unwrap_or_else(|| cfg.dictation.hotkey.clone());
    let cmd_str = args.command_hotkey.clone().unwrap_or_else(|| cfg.dictation.command_hotkey.clone());
    let trig_str = args.trigger_key.clone().unwrap_or_else(|| cfg.dictation.trigger_key.clone());
    let rec_str = args.record_hotkey.clone().unwrap_or_else(|| cfg.dictation.record_hotkey.clone());
    let hotkey = opt_hotkey(&hk_str)?;
    let cmd_hotkey = opt_hotkey(&cmd_str)?;
    let trigger = TriggerKey::parse(&trig_str).unwrap_or_else(|e| {
        eprintln!("attention : {e:#} : touche ignorée");
        bad_setting.set(true);
        None
    });

    // Mode Enregistrement : touche de déclenchement + Espace, ou raccourci classique.
    let r = rec_str.trim().to_lowercase().replace(' ', "");
    let (record_via_trigger, record_hotkey, record_label) = if r.is_empty() || r == "none" {
        (false, None, None)
    } else if let Some(rest) = r.strip_prefix("fn+").or_else(|| r.strip_prefix("trigger+")) {
        match trigger {
            _ if rest != "space" && rest != "espace" => {
                eprintln!("attention : record_hotkey : seule la combinaison « fn+space » est gérée avec la touche Fn");
                bad_setting.set(true);
                (false, None, None)
            }
            Some(t) => (true, None, Some(format!("{}+Espace", t.label))),
            None => {
                eprintln!(
                    "attention : record_hotkey « {rec_str} » ignoré : aucune touche de déclenchement (trigger_key)"
                );
                (false, None, None)
            }
        }
    } else {
        match opt_hotkey(&rec_str)? {
            Some(h) => (false, Some(h), Some(rec_str.clone())),
            None => (false, None, None),
        }
    };

    let model = dictation_model(&cfg, args.model.as_deref());
    // Sans modèle (premier lancement), le démon démarre quand même : la fenêtre de bienvenue
    // propose le téléchargement, la dictée s'active dès qu'il est fini.
    let profile = Arc::new(Mutex::new(args.profile.clone().unwrap_or_else(|| cfg.dictation.profile.clone())));
    if !cfg.profiles.contains_key(&*lock(&profile)) {
        eprintln!("attention : profil inconnu « {} » : profil « brut » utilisé", lock(&profile));
        *lock(&profile) = "brut".into();
        bad_setting.set(true);
    }
    if !accessibility_trusted() {
        eprintln!(
            "attention : Accessibilité non autorisée : la touche Fn et le collage au curseur ne fonctionneront pas.\n   Réglages Système > Confidentialité et sécurité > Accessibilité : ajoutez votre terminal (ou vocscript)."
        );
    }
    if let Some(t) = trigger {
        if t.keycode == 63 {
            let usage = keytap::globe_key_usage();
            if usage != Some(0) {
                eprintln!(
                    "attention : touche Fn (globe) réglée sur « {} » : un appui isolé déclenchera aussi cette action.\n   Réglages Système > Clavier > « Appuyer sur la touche Globe pour » : Ne rien faire.",
                    keytap::globe_usage_label(usage)
                );
            }
        }
        if running_app("Willow Voice.app") {
            eprintln!(
                "attention : Willow Voice est ouvert : il utilise aussi la touche Fn. Quittez-le pour éviter une double dictée."
            );
        }
    }

    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
        // ne pas voler le focus au lancement : le texte doit aller dans l'app de l'utilisateur
        event_loop.set_activate_ignoring_other_apps(false);
    }
    let proxy = event_loop.create_proxy();
    {
        let p = proxy.clone();
        super::learn::set_notifier(move |msg| {
            let _ = p.send_event(UserEvent::Learned(msg));
        });
    }
    {
        let p = proxy.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |e| {
            let _ = p.send_event(UserEvent::Hotkey(e));
        }));
        let p = proxy.clone();
        MenuEvent::set_event_handler(Some(move |e| {
            let _ = p.send_event(UserEvent::Menu(e));
        }));
    }
    {
        // `pkill -USR1 -f "vocscript dictate"` démarre ou termine un enregistrement.
        unsafe {
            libc::signal(libc::SIGUSR1, on_sigusr1 as extern "C" fn(libc::c_int) as libc::sighandler_t);
            libc::signal(libc::SIGTERM, on_sigterm as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
        let p = proxy.clone();
        std::thread::Builder::new().name("signal".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(150));
                if RECORD_SIGNAL.swap(false, Ordering::SeqCst) && p.send_event(UserEvent::RecordToggle).is_err() {
                    break;
                }
                if QUIT_SIGNAL.swap(false, Ordering::SeqCst) && p.send_event(UserEvent::Quit).is_err() {
                    break;
                }
            }
        })?;
    }
    let manager = GlobalHotKeyManager::new().context("gestionnaire de raccourcis")?;
    let register = |hk: Option<HotKey>, label: &str| -> Option<HotKey> {
        let hk = hk?;
        match manager.register(hk) {
            Ok(()) => Some(hk),
            Err(e) => {
                eprintln!("attention : raccourci « {label} » indisponible (déjà utilisé par une autre app ?) : {e}");
                None
            }
        }
    };
    let hotkey = register(hotkey, &hk_str);
    let cmd_hotkey = register(cmd_hotkey, &cmd_str);
    let record_hotkey = register(record_hotkey, &rec_str);

    let mut trigger_ok = trigger;
    if let Some(t) = trigger {
        let p = proxy.clone();
        if let Err(e) = keytap::start(t, record_via_trigger, move |ev| {
            let _ = p.send_event(UserEvent::Key(ev));
        }) {
            eprintln!("attention : touche {} indisponible : {e:#}", t.label);
            // premier lancement : l'assistant explique déjà l'autorisation à donner
            if !first_run_pending() {
                notify(
                    "vocscript",
                    &format!("touche {} indisponible : autorisez vocscript dans Accessibilité", t.label),
                );
            }
            trigger_ok = None;
        }
    }
    let record_via_trigger = record_via_trigger && trigger_ok.is_some();
    let record_label = if record_via_trigger || record_hotkey.is_some() { record_label } else { None };

    let level = Arc::new(AtomicU32::new(0));
    let rec_level = Arc::new(AtomicU32::new(0));
    let (audio_tx, audio_rx) = mpsc::channel::<AudioCmd>();
    let (work_tx, work_rx) = mpsc::channel::<Work>();
    // « une dictée attend » : levé par le fil audio, lu par la transcription d'un enregistrement
    let take_pending = Arc::new(AtomicBool::new(false));
    let discards = Discards::default();
    let mic = Arc::new(MicProbe::default());
    {
        let (c, p, l, rl, tp) = (cfg.clone(), proxy.clone(), level.clone(), rec_level.clone(), take_pending.clone());
        let m = mic.clone();
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || audio_thread(c, audio_rx, work_tx, p, l, rl, tp, m))?;
        let (c, p, pr, m, dq) = (cfg.clone(), proxy.clone(), profile.clone(), model.clone(), discards.clone());
        std::thread::Builder::new()
            .name("asr".into())
            .spawn(move || supervised_processing(c, m, work_rx, p, pr, take_pending, dq))?;
    }

    let mut hints = Vec::new();
    if let Some(t) = trigger_ok {
        hints.push(format!("{0} maintenue : dicter · double {0} : mains libres", t.label));
    }
    if let Some(l) = &record_label {
        hints.push(format!("{l} : enregistrer (réunion, note vocale)"));
    }
    if hotkey.is_some() {
        hints.push(format!("{hk_str} : maintenir ou appui bref"));
    }
    if cmd_hotkey.is_some() {
        hints.push(format!("{cmd_str} : commande sur la sélection"));
    }
    if hints.is_empty() {
        // aucun moyen de dicter : l'app reste ouverte et la fenêtre des réglages s'ouvre
        eprintln!("attention : aucun déclencheur disponible (trigger_key, hotkey, record_hotkey)");
        hints.push("Aucun raccourci : réglez-en un dans Réglages > Dictée".to_string());
        bad_setting.set(true);
    }
    // Version et date du binaire : dit, après coup, quel code tournait pendant une panne.
    let built = std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|m| m.modified())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| "date inconnue".into());
    eprintln!("vocscript {} (binaire du {built}) — processus {}", env!("CARGO_PKG_VERSION"), std::process::id());
    eprintln!("vocscript dictée — {} — Ctrl+C pour quitter", hints.join(" · "));
    eprintln!("chargement du modèle {model}…");
    let cfg_double_tap = cfg.dictation.double_tap_ms.clamp(150, 1000);

    let mut d = Daemon {
        hk_label: hk_str.clone(),
        cfg,
        proxy,
        audio_tx,
        manager,
        escape: HotKey::new(None, Code::Escape),
        escape_on: false,
        hotkey,
        cmd_hotkey,
        record_hotkey,
        record_via_trigger,
        record_label,
        trigger: trigger_ok,
        hints,
        no_tray: args.no_tray,
        tray: None,
        hud: None,
        panel: None,
        state: RecState::Idle,
        fnk: FnKey::new(Duration::from_millis(cfg_double_tap)),
        rec_phase: RecPhase::Hidden,
        rec_session: 0,
        rec_result: None,
        rec_discard: discards,
        hud_until: None,
        hud_rebuilt: None,
        ax_check: (!accessibility_trusted()).then(|| Instant::now() + AX_POLL),
        level,
        rec_level,
        profile,
        hud_busy: false,
        busy: false,
        ready: false,
        last_text: String::new(),
        quit: false,
        listen: None,
        fn_down: None,
        fn_up: None,
        fn_press_ms: 0,
        fn_missed: None,
        mic,
        mic_warned: false,
        mic_opening: false,
        limit_left: None,
        rec_finishing: Vec::new(),
        rec_stopped_at: None,
        engine_error: None,
        model_name: String::new(),
        health_at: Instant::now() + HEALTH_TICK,
        secure_input: false,
        main_win: None,
        main_url: None,
        app_menu: None,
        setup_needed: false,
        relaunch: None,
        relaunch_wait_logged: false,
        // fixée par `init` (état gardé sur le disque)
        update_next: u64::MAX,
        update_checking: false,
        update_available: None,
        exit_code: 0,
        main_poll: None,
        main_page: String::new(),
        first_run: first_run_pending(),
        bad_setting: bad_setting.get(),
        main_prev_app: None,
    };

    event_loop.run(move |event, elwt, control_flow| {
        match event {
            Event::NewEvents(StartCause::Init) => d.init(elwt),
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => d.tick(elwt),
            Event::UserEvent(ev) => {
                d.on_event(elwt, ev);
                d.refresh_tray();
            }
            Event::WindowEvent { window_id, event, .. } => d.on_window(elwt, window_id, &event),
            // App rouverte (double-clic dans le Finder, Dock, Spotlight) alors qu'elle tourne déjà.
            Event::Reopen { .. } => d.open_main(elwt, ""),
            _ => {}
        }
        *control_flow = if d.quit {
            ControlFlow::ExitWithCode(d.exit_code)
        } else {
            match d.next_wake() {
                Some(t) => ControlFlow::WaitUntil(t),
                None => ControlFlow::Wait,
            }
        };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats_of(x: &[f32]) -> crate::audio::TakeStats {
        crate::audio::take_stats(x, SAMPLE_RATE)
    }

    #[test]
    fn limit_warning_window() {
        let w = |s| limit_window(Duration::from_secs(s)).map(|d| d.as_secs());
        assert_eq!(w(45), None, "limite très courte : pas d'alerte");
        assert_eq!(w(60), Some(30));
        assert_eq!(w(240), Some(60));
        assert_eq!(w(600), Some(120));
        assert_eq!(w(1800), Some(120));
        assert_eq!(left_label(120), "2:00");
        assert_eq!(left_label(95), "1:35");
        assert_eq!(left_label(31), "0:31");
        assert_eq!(left_label(30), "30 s");
        assert_eq!(left_label(1), "1 s");
    }

    #[test]
    fn limit_labels() {
        assert_eq!(limit_label(600), "10 min");
        assert_eq!(limit_label(90), "1 min 30 s");
        assert_eq!(limit_label(45), "45 s");
        assert_eq!(limit_label(0), "5 s"); // plancher du fil audio
    }

    #[test]
    fn precheck_reasons() {
        assert_eq!(precheck(&stats_of(&[]), 350), Some(DropReason::NoSamples));
        assert_eq!(precheck(&stats_of(&[0.2; 1600]), 350), Some(DropReason::TooShort)); // 100 ms
        assert_eq!(precheck(&stats_of(&vec![0.0; 16000]), 350), Some(DropReason::DigitalSilence));
        assert_eq!(precheck(&stats_of(&vec![0.00005; 16000]), 350), Some(DropReason::DigitalSilence));
        assert_eq!(precheck(&stats_of(&vec![0.001; 16000]), 350), None);
    }

    #[test]
    fn faint_take_is_too_quiet_but_speech_passes() {
        // bruit de fond faible : du signal, mais pas de voix même après normalisation
        let faint: Vec<f32> = (0..16000).map(|i| 0.0004 * ((i * 7919 % 101) as f32 / 50.0 - 1.0)).collect();
        assert_eq!(precheck(&stats_of(&faint), 350), None);
        assert!(super::super::prepare_take(&faint).is_none());
        let tone: Vec<f32> = (0..16000).map(|i| 0.2 * (i as f32 * 0.09).sin()).collect();
        assert!(super::super::prepare_take(&tone).is_some());
    }

    #[test]
    fn hud_messages() {
        let d = |reason, audio: &[f32], wall_ms| Dropped {
            reason,
            stats: stats_of(audio),
            wall_ms,
            device: "Casque Bluetooth".into(),
        };
        let silent = d(DropReason::DigitalSilence, &vec![0.0; 16000], 1000);
        assert!(silent.hud_message().unwrap().contains("Casque Bluetooth"));
        assert!(silent.log_line().contains("1er son à jamais"), "{}", silent.log_line());
        // prise réellement brève : rien à signaler
        assert_eq!(d(DropReason::TooShort, &[0.2; 1600], 300).hud_message(), None);
        // 5 s à l'horloge, 100 ms d'audio : le micro n'a presque rien envoyé
        assert!(d(DropReason::TooShort, &[0.2; 1600], 5000).hud_message().unwrap().starts_with("Presque aucun son"));
        assert!(d(DropReason::NoSamples, &[], 5000).hud_message().unwrap().starts_with("Aucun son reçu"));
    }

    fn take() -> Work {
        Work::Take(Job {
            samples: vec![],
            rate: SAMPLE_RATE,
            kind: Kind::Dictation,
            app: AppContext::default(),
            released_at: Instant::now(),
            device: String::new(),
            wall_ms: 0,
        })
    }

    #[test]
    fn ended_recording_loses_its_live_chunks() {
        let chunk = |s| Work::RecChunk { session: s, offset: 0.0, samples16: vec![] };
        let fin = |s| Work::RecFinal { session: s, path: PathBuf::new(), stereo: false, started: chrono::Local::now() };
        let mut q = WorkQueue::default();
        q.push(chunk(1));
        q.push(chunk(2));
        q.push(chunk(1));
        q.push(take());
        q.push(fin(1)); // l'enregistrement 1 se termine : ses blocs en attente sont jetés
        q.push(chunk(1)); // un bloc en retard du même enregistrement est refusé
        q.push(chunk(2)); // l'enregistrement suivant garde son texte en direct
        assert!(q.take_dictation().is_some(), "la dictée reste servie en premier");
        assert!(matches!(q.next(), Some(Work::RecFinal { session: 1, .. })));
        assert!(matches!(q.take_chunk(), Some((2, _, _))));
        assert!(matches!(q.take_chunk(), Some((2, _, _))));
        assert!(q.take_chunk().is_none());
        assert!(q.next().is_none());
    }

    #[test]
    fn mic_silent_messages_name_the_cause() {
        let muted = mic_silent_message("Casque Bluetooth", true, true);
        assert!(muted.contains("Casque Bluetooth") && muted.contains("muet"), "{muted}");
        assert!(mic_silent_message("Casque", false, true).starts_with("Aucun son reçu"));
        assert!(mic_silent_message("Casque", false, false).contains("que du silence"));
        // sans nom de périphérique, le message reste lisible
        assert!(mic_silent_message("", false, false).contains("« micro »"));
    }

    #[test]
    fn dictation_first_then_final_then_live() {
        let chunk = |s| Work::RecChunk { session: s, offset: 0.0, samples16: vec![] };
        let fin = Work::RecFinal { session: 9, path: PathBuf::new(), stereo: false, started: chrono::Local::now() };
        let mut q: VecDeque<Work> = [chunk(1), chunk(2), fin, take()].into_iter().collect();
        assert!(matches!(pick_next(&mut q), Some(Work::Take(_))));
        assert!(matches!(pick_next(&mut q), Some(Work::RecFinal { .. })));
        assert!(matches!(pick_next(&mut q), Some(Work::RecChunk { session: 1, .. })));
        assert!(matches!(pick_next(&mut q), Some(Work::RecChunk { session: 2, .. })));
        assert!(pick_next(&mut q).is_none());
    }
}
