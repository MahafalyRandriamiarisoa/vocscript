//! Dictée : touche Fn façon Willow Voice (maintenir = push-to-talk, double appui = mains libres),
//! raccourci classique, mode Enregistrement façon ChatGPT, insertion au curseur, profils et règles
//! par application, mode commande sur la sélection, icône dans la barre des menus, historique local.

pub mod ax;
pub mod context;
mod daemon;
pub mod fnkey;
#[cfg(target_os = "macos")]
mod hud_native;
pub mod insert;
pub mod keytap;
pub mod learn;
mod mainwin;
pub mod system;
mod trayicon;
mod ui;

pub use context::accessibility_trusted;
pub use mainwin::fatal_alert;

use crate::asr::AsrOptions;
use crate::asr::whisper::Engine;
use crate::asr::whisper::Hooks;
use crate::audio::{self, SAMPLE_RATE, capture::Recorder};
use crate::config::{Config, Dictionary};
use crate::{store, text};
use anyhow::Result;
use clap::Args;
use context::frontmost_app;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Args, Clone)]
pub struct DictateArgs {
    /// Touche seule de déclenchement : fn, right_option, right_command, right_control, right_shift, none.
    #[arg(long)]
    pub trigger_key: Option<String>,
    /// Mode Enregistrement : "fn+space", un raccourci ("ctrl+alt+r") ou "" pour le désactiver.
    #[arg(long)]
    pub record_hotkey: Option<String>,
    /// Raccourci classique (ex. "alt+space", "ctrl+alt+d", "F13", "" = aucun).
    #[arg(long)]
    pub hotkey: Option<String>,
    /// Raccourci du mode commande (instruction appliquée à la sélection).
    #[arg(long)]
    pub command_hotkey: Option<String>,
    /// Profil par défaut (brut, propre, email, message, prompt, notes, anglais...).
    #[arg(short, long)]
    pub profile: Option<String>,
    #[arg(short, long)]
    pub model: Option<String>,
    /// Pas d'icône dans la barre des menus.
    #[arg(long)]
    pub no_tray: bool,
    /// Une seule dictée dans le terminal (Entrée pour terminer) ; le texte va sur la sortie standard.
    #[arg(long)]
    pub once: bool,
    /// Avec --once : utilise un fichier audio au lieu du micro.
    #[arg(long, requires = "once")]
    pub from_file: Option<PathBuf>,
    /// Avec --once : insère aussi le texte dans l'application active.
    #[arg(long, requires = "once")]
    pub insert: bool,
}

pub(crate) fn dictation_model(cfg: &Config, override_: Option<&str>) -> String {
    override_.map(String::from).unwrap_or_else(|| {
        if cfg.general.dictation_model.is_empty() {
            cfg.general.model.clone()
        } else {
            cfg.general.dictation_model.clone()
        }
    })
}

/// Au-delà de cette durée (plus d'une fenêtre Whisper de 30 s), la prise passe par le VAD Silero
/// avant Whisper, comme un fichier : seules les zones de parole sont transcrites. Sans lui, une
/// longue dictée entrecoupée de pauses (relecture à l'écran) perdait des passages entiers. Les
/// prises plus courtes gardent le chemin mesuré par le banc (encodeur réduit, sans VAD).
const LONG_TAKE_VAD_S: f64 = 30.0;

/// Seuil du VAD pour ces longues prises, plus bas que celui des fichiers : il ne s'agit que de
/// retirer les longs silences, pas de trier la parole. Au seuil des fichiers (0,5), une phrase
/// dite 7 dB plus bas que le reste sautait.
const DICTATION_VAD_THRESHOLD: f32 = 0.3;

/// Reconnaissance d'une prise de dictée (16 kHz) : silence rogné, gain, Whisper.
pub fn transcribe_take(
    engine: &Engine,
    cfg: &Config,
    dict: &Dictionary,
    samples16: &[f32],
    profile: &str,
) -> Result<(String, String)> {
    transcribe_take_with(engine, cfg, dict, samples16, profile, Hooks::default())
}

/// Silence rogné et gain : la prise prête pour Whisper, ou `None` si elle ne contient pas de voix
/// (même après normalisation, mode « chuchoté »).
pub(crate) fn prepare_take(samples16: &[f32]) -> Option<Vec<f32>> {
    let (s, e) = audio::trim_silence(samples16, SAMPLE_RATE);
    let mut take = samples16[s..e].to_vec();
    if !audio::has_voice(&take, SAMPLE_RATE) {
        audio::normalize_peak(&mut take);
        if !audio::has_voice(&take, SAMPLE_RATE) {
            return None;
        }
    } else {
        audio::normalize_peak(&mut take);
    }
    Some(take)
}

pub(crate) fn transcribe_take_with(
    engine: &Engine,
    cfg: &Config,
    dict: &Dictionary,
    samples16: &[f32],
    profile: &str,
    hooks: Hooks,
) -> Result<(String, String)> {
    let Some(take) = prepare_take(samples16) else { return Ok((String::new(), String::new())) };
    let p = cfg.profile(profile);
    let lang = if p.language.is_empty() { cfg.general.language.clone() } else { p.language.clone() };
    let long = take.len() as f64 / SAMPLE_RATE as f64 > LONG_TAKE_VAD_S;
    // VOCSCRIPT_DICT_VAD=0|1 (caché) : force le chemin sans / avec VAD, pour comparer.
    let vad = match std::env::var("VOCSCRIPT_DICT_VAD").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => long && cfg.general.vad,
    };
    let mut opts = AsrOptions {
        language: Config::language_opt(&lang),
        translate: p.translate,
        prompt: text::dictionary::whisper_prompt(dict, ""),
        threads: cfg.threads(),
        vad: vad && engine.has_vad(),
        beam_size: 0,
        drop_annotations: true,
        adaptive_audio_ctx: cfg.dictation.fast_encoder,
        // VOCSCRIPT_DICT_VAD_SEUIL (caché) : autre seuil, pour comparer.
        vad_threshold: std::env::var("VOCSCRIPT_DICT_VAD_SEUIL")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DICTATION_VAD_THRESHOLD),
        ..Default::default()
    };
    let mut out = engine.transcribe(&take, &opts, hooks)?;
    if opts.vad && out.segments.is_empty() {
        // Le VAD n'a rien gardé d'une prise où le contrôle de voix a entendu quelque chose :
        // le chemin sans VAD plutôt que rien.
        opts.vad = false;
        out = engine.transcribe(&take, &opts, Hooks::default())?;
    }
    if std::env::var_os("VOCSCRIPT_DEBUG_SEGS").is_some() {
        for s in &out.segments {
            eprintln!(
                "seg {:8.2} {:8.2} nsp {:.3} mots {}",
                s.start,
                s.end,
                s.no_speech_prob,
                s.text.split_whitespace().count()
            );
        }
    }
    let raw = out.segments.iter().map(|s| s.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
    Ok((raw, out.language))
}

pub(crate) fn save_take(samples16: &[f32]) -> Option<String> {
    let p = crate::config::audio_dir().join(format!("{}.wav", chrono::Local::now().format("%Y%m%d-%H%M%S-%3f")));
    audio::write_wav(&p, &[samples16], SAMPLE_RATE).ok()?;
    Some(p.to_string_lossy().into_owned())
}

pub fn run(cfg: Config, args: DictateArgs) -> Result<()> {
    if args.once {
        return run_once(&cfg, &args);
    }
    daemon::run(cfg, args)
}

fn run_once(cfg: &Config, args: &DictateArgs) -> Result<()> {
    let dict = Dictionary::load()?;
    let engine = crate::load_engine(cfg, Some(&dictation_model(cfg, args.model.as_deref())))?;
    let app = frontmost_app();
    let (samples16, released) = match &args.from_file {
        Some(f) => (audio::decode::decode_file(f, false)?.mono(), Instant::now()),
        None => {
            let rec = Recorder::start(&cfg.dictation.input_device)?;
            eprintln!("micro : {} — parlez, puis Entrée pour terminer…", rec.device);
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let released = Instant::now();
            let (raw, rate) = (rec.drain(), rec.rate);
            drop(rec);
            (audio::resample::resample(&raw, rate, SAMPLE_RATE), released)
        }
    };
    let profile = args.profile.clone().unwrap_or_else(|| {
        cfg.rule_for_app(&app.bundle_id, &app.name)
            .map(|r| r.profile.clone())
            .unwrap_or_else(|| cfg.dictation.profile.clone())
    });
    let (raw, lang) = transcribe_take(&engine, cfg, &dict, &samples16, &profile)?;
    let p = text::process_dictation(cfg, &dict, &raw, &profile, &app.name, &lang);
    if let Some(e) = &p.llm_error {
        eprintln!("LLM : {e}");
    }
    let latency = released.elapsed().as_millis() as i64;
    println!("{}", p.text);
    eprintln!("[{} ms, profil {profile}{}]", latency, if p.llm_used { ", LLM" } else { "" });
    if args.insert && !p.text.is_empty() {
        insert::insert(&p.text, &cfg.dictation.insert, cfg.dictation.restore_clipboard)?;
    }
    if cfg.history.enabled && !p.text.is_empty() {
        store::Store::open()?.insert_dictation(&store::Dictation {
            app: app.name,
            profile,
            raw_text: raw,
            final_text: p.text,
            duration_ms: (samples16.len() as f64 / SAMPLE_RATE as f64 * 1000.0) as i64,
            latency_ms: latency,
            model: engine.model_name.clone(),
            language: lang,
            audio_path: if cfg.dictation.keep_audio {
                save_take(&samples16).unwrap_or_default()
            } else {
                String::new()
            },
            llm: p.llm_used,
            ..Default::default()
        })?;
    }
    Ok(())
}
