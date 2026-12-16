//! Moteur de reconnaissance whisper.cpp (Metal sur Apple Silicon).

use super::{AsrOptions, Segment, VAD_THRESHOLD, Word, is_annotation, is_hallucination, models};
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperVadContext, WhisperVadContextParams,
    WhisperVadParams,
};

pub struct Engine {
    ctx: WhisperContext,
    pub model_name: String,
    pub model_path: PathBuf,
    vad_model: Option<String>,
    vad: Mutex<Option<WhisperVadContext>>,
    pub multilingual: bool,
    /// horodatage des mots par alignement DTW (plus précis, sans flash attention)
    dtw: bool,
    /// État de calcul gardé d'une transcription à l'autre : sa création (tampons, mémoire Metal)
    /// coûtait à chaque dictée. Repris seulement pour les mêmes réglages (voir [`StateKey`]),
    /// sinon un état neuf ; pris s'il est libre, sinon un état neuf (appels simultanés).
    spare: Mutex<Option<(StateKey, whisper_rs::WhisperState)>>,
}

/// Réglages pour lesquels un état whisper gardé peut resservir. Un état repris avec une autre
/// taille d'encodeur (`audio_ctx`, qui suit la durée de la prise quand `fast_encoder` est actif)
/// sortait du charabia multilingue (« ou haveock J've got a », « Don לק ») : 28 % de mots faux au
/// banc contre 1,9 % avec un état neuf, le 08/12. Même taille d'encodeur : aucun écart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct StateKey {
    /// 0 = encodeur complet (30 s)
    audio_ctx: i32,
    beam_size: u32,
    token_timestamps: bool,
}

/// Têtes d'alignement DTW connues pour ce modèle (d'après son nom).
fn dtw_preset(name: &str) -> Option<whisper_rs::DtwModelPreset> {
    use whisper_rs::DtwModelPreset as P;
    let n = name.to_lowercase();
    let en = n.contains(".en");
    Some(if n.contains("large-v3-turbo") {
        P::LargeV3Turbo
    } else if n.contains("large-v3") {
        P::LargeV3
    } else if n.contains("large-v2") {
        P::LargeV2
    } else if n.contains("large") {
        P::LargeV1
    } else if n.contains("medium") {
        if en { P::MediumEn } else { P::Medium }
    } else if n.contains("small") {
        if en { P::SmallEn } else { P::Small }
    } else if n.contains("base") {
        if en { P::BaseEn } else { P::Base }
    } else if n.contains("tiny") {
        if en { P::TinyEn } else { P::Tiny }
    } else {
        return None;
    })
}

/// Correspondance temps « audio sans silences » -> temps d'origine.
struct VadMap {
    /// (début traité, fin traitée, début d'origine), en secondes
    pieces: Vec<(f64, f64, f64)>,
}

impl VadMap {
    fn map(&self, t: f64) -> f64 {
        let i = self.pieces.partition_point(|p| p.0 <= t).saturating_sub(1);
        match self.pieces.get(i) {
            Some(&(ps, pe, os)) => os + (t - ps).clamp(0.0, pe - ps),
            None => t,
        }
    }
}

#[derive(Default)]
pub struct Hooks {
    pub progress: Option<Box<dyn FnMut(i32) + Send>>,
    /// (début s, fin s, texte) à chaque nouveau segment.
    pub on_segment: Option<Box<dyn FnMut(f64, f64, &str) + Send>>,
    pub abort: Option<Arc<AtomicBool>>,
    /// Drapeau levé (une dictée attend) : la transcription s'arrête proprement avant la fenêtre
    /// de 30 s suivante, dès qu'elle a produit un segment, et `AsrOutput::stopped_at` dit où
    /// reprendre.
    pub yield_flag: Option<Arc<AtomicBool>>,
}

/// État du point de cession, lu par whisper.cpp avant chaque fenêtre.
struct YieldCtx {
    flag: Arc<AtomicBool>,
    yielded: bool,
}

/// Appelé par whisper.cpp avant d'encoder chaque fenêtre de 30 s : `false` arrête la passe ici,
/// les fenêtres terminées restant dans l'état. Seulement si la passe a déjà produit un segment,
/// pour que la reprise avance toujours.
unsafe extern "C" fn yield_at_window(
    _ctx: *mut whisper_rs::whisper_rs_sys::whisper_context,
    state: *mut whisper_rs::whisper_rs_sys::whisper_state,
    user: *mut std::ffi::c_void,
) -> bool {
    // SAFETY : `user` pointe sur le YieldCtx gardé en vie par `transcribe` pendant tout l'appel.
    let y = unsafe { &mut *(user as *mut YieldCtx) };
    if y.flag.load(Ordering::Relaxed)
        && unsafe { whisper_rs::whisper_rs_sys::whisper_full_n_segments_from_state(state) } > 0
    {
        y.yielded = true;
        return false;
    }
    true
}

/// Silero VAD seul, sans modèle Whisper : l'écoute continue trie la parole sur le Mac même
/// quand la transcription est faite sur un autre appareil.
pub struct Vad {
    ctx: WhisperVadContext,
}

impl Vad {
    /// None si le modèle VAD n'est pas installé.
    pub fn load() -> Result<Option<Self>> {
        let Some(path) = models::vad_model_path() else { return Ok(None) };
        let path = path.to_str().ok_or_else(|| anyhow!("chemin non UTF-8"))?.to_string();
        if std::env::var_os("VOCSCRIPT_DEBUG").is_none() {
            whisper_rs::install_logging_hooks();
        }
        Ok(Some(Self { ctx: new_vad_ctx(&path)? }))
    }

    /// Zones de parole (indices d'échantillons, 16 kHz).
    pub fn regions(&mut self, samples: &[f32]) -> Result<Vec<(usize, usize)>> {
        vad_regions(&mut self.ctx, samples, VAD_THRESHOLD)
    }
}

fn new_vad_ctx(path: &str) -> Result<WhisperVadContext> {
    let mut cp = WhisperVadContextParams::new();
    cp.set_n_threads(4);
    cp.set_use_gpu(false);
    WhisperVadContext::new(path, cp).context("chargement du modèle VAD")
}

fn vad_regions(vctx: &mut WhisperVadContext, samples: &[f32], threshold: f32) -> Result<Vec<(usize, usize)>> {
    let mut vp = WhisperVadParams::new();
    vp.set_threshold(threshold);
    vp.set_min_speech_duration(250);
    vp.set_min_silence_duration(500);
    vp.set_speech_pad(200);
    let segs = vctx.segments_from_samples(vp, samples).context("VAD")?;
    let sr = super::super::audio::SAMPLE_RATE as f64;
    let mut v: Vec<(usize, usize)> = segs
        .map(|s| {
            let a = ((s.start as f64 / 100.0) * sr) as usize;
            let b = ((s.end as f64 / 100.0) * sr) as usize;
            (a.min(samples.len()), b.min(samples.len()))
        })
        .filter(|(a, b)| b > a)
        .collect();
    v.sort();
    Ok(v)
}

pub struct AsrOutput {
    pub segments: Vec<Segment>,
    pub language: String,
    /// Passe arrêtée par `Hooks::yield_flag` : reprendre l'audio à partir de cet instant (s, temps
    /// de l'entrée). None : transcription complète.
    pub stopped_at: Option<f64>,
}

impl Engine {
    pub fn load(path: &Path, use_gpu: bool) -> Result<Self> {
        Self::load_with(path, use_gpu, false)
    }

    /// `dtw` : horodatage des mots par alignement DTW (têtes d'attention du modèle). Bien plus
    /// précis aux changements de voix (banc Simsamu, tours parfaits : 3,9 % -> 0,8 % de mots mal
    /// attribués), mais sans flash attention : transcription ~40 % plus lente. Réservé aux
    /// enregistrements diarisés ; VOCSCRIPT_DTW=1 le force partout.
    pub fn load_with(path: &Path, use_gpu: bool, dtw: bool) -> Result<Self> {
        if std::env::var_os("VOCSCRIPT_DEBUG").is_none() {
            whisper_rs::install_logging_hooks(); // whisper.cpp reste silencieux
        }
        let mut p = WhisperContextParameters::default();
        p.use_gpu(use_gpu);
        p.flash_attn = use_gpu;
        let preset = dtw_preset(&models::display_name(path));
        let dtw = (dtw || std::env::var_os("VOCSCRIPT_DTW").is_some()) && preset.is_some();
        if let (true, Some(model_preset)) = (dtw, preset) {
            p.flash_attn = false; // incompatible avec DTW dans whisper.cpp
            p.dtw_parameters(whisper_rs::DtwParameters {
                mode: whisper_rs::DtwMode::ModelPreset { model_preset },
                ..Default::default()
            });
        }
        let ctx = WhisperContext::new_with_params(path.to_str().ok_or_else(|| anyhow!("chemin non UTF-8"))?, p)
            .with_context(|| format!("chargement du modèle {}", path.display()))?;
        let multilingual = ctx.is_multilingual();
        Ok(Self {
            ctx,
            model_name: models::display_name(path),
            model_path: path.to_path_buf(),
            vad_model: models::vad_model_path().and_then(|p| p.to_str().map(|s| s.to_string())),
            vad: Mutex::new(None),
            multilingual,
            dtw,
            spare: Mutex::new(None),
        })
    }

    pub fn has_vad(&self) -> bool {
        self.vad_model.is_some()
    }

    /// Horodatage des mots par DTW actif.
    pub fn has_dtw(&self) -> bool {
        self.dtw
    }

    /// Le modèle a des têtes d'alignement connues (DTW possible).
    pub fn dtw_available(&self) -> bool {
        dtw_preset(&self.model_name).is_some()
    }

    /// Zones de parole (indices d'échantillons) détectées par Silero VAD.
    /// NB : whisper.cpp n'applique pas son VAD intégré via `whisper_full_with_state`
    /// (chemin utilisé par whisper-rs) ; on le fait donc ici.
    pub fn speech_regions(&self, samples: &[f32], threshold: f32) -> Result<Option<Vec<(usize, usize)>>> {
        let Some(path) = &self.vad_model else { return Ok(None) };
        let mut guard = self.vad.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(new_vad_ctx(path)?);
        }
        match guard.as_mut() {
            Some(ctx) => vad_regions(ctx, samples, threshold).map(Some),
            None => Ok(None),
        }
    }

    pub fn transcribe(&self, samples: &[f32], opts: &AsrOptions, hooks: Hooks) -> Result<AsrOutput> {
        if samples.is_empty() {
            return Ok(AsrOutput {
                segments: vec![],
                language: opts.language.clone().unwrap_or_default(),
                stopped_at: None,
            });
        }
        let strategy = if opts.beam_size > 1 {
            SamplingStrategy::BeamSearch { beam_size: opts.beam_size as i32, patience: -1.0 }
        } else {
            SamplingStrategy::Greedy { best_of: 1 }
        };
        let lang: String = match &opts.language {
            Some(l) if self.multilingual => l.clone(),
            Some(_) => "en".into(),
            None => "auto".into(),
        };
        let mut params = FullParams::new(strategy);
        params.set_n_threads(opts.threads.max(1) as i32);
        params.set_translate(opts.translate);
        params.set_language(Some(&lang));
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_suppress_nst(true);
        params.set_suppress_blank(true);
        let want_tokens = opts.word_timestamps || opts.max_len > 0;
        params.set_token_timestamps(want_tokens);
        if opts.max_len > 0 {
            params.set_max_len(opts.max_len as i32);
            params.set_split_on_word(true);
        }
        if !opts.prompt.trim().is_empty() {
            params.set_initial_prompt(&opts.prompt.replace('\0', " "));
        }
        // VAD Silero : seules les zones de parole sont transcrites (plus rapide, moins
        // d'hallucinations, horodatages justes après un long silence).
        let sr = super::super::audio::SAMPLE_RATE as f64;
        let mut vad_map: Option<VadMap> = None;
        let mut owned: Vec<f32>;
        let mut audio: &[f32] = samples;
        if opts.vad
            && samples.len() > super::super::audio::SAMPLE_RATE as usize * 2
            && let Some(regions) = self.speech_regions(samples, opts.vad_threshold)?
        {
            if regions.is_empty() {
                return Ok(AsrOutput {
                    segments: vec![],
                    language: opts.language.clone().unwrap_or_default(),
                    stopped_at: None,
                });
            }
            let gap = (0.1 * sr) as usize;
            owned = Vec::with_capacity(samples.len());
            let mut pieces = Vec::with_capacity(regions.len());
            for (a, b) in regions {
                let ps = owned.len() as f64 / sr;
                owned.extend_from_slice(&samples[a..b]);
                pieces.push((ps, owned.len() as f64 / sr, a as f64 / sr));
                owned.extend(std::iter::repeat_n(0.0, gap));
            }
            audio = &owned;
            vad_map = Some(VadMap { pieces });
        }
        let mut audio_ctx = 0;
        if opts.adaptive_audio_ctx && audio.len() < super::super::audio::SAMPLE_RATE as usize * 28 {
            // 1500 trames = 30 s ; marge de 2 s, arrondi à 64 trames, minimum 384 (7,7 s).
            // Gain mesuré (M3, turbo q5_0, prises de 4-10 s) : latence divisée par 2 à 3.
            let min_ctx: f64 = 384.0;
            let secs = audio.len() as f64 / sr + 2.0;
            audio_ctx = (((secs * 50.0) / 64.0).ceil() * 64.0).clamp(min_ctx, 1500.0) as i32;
            params.set_audio_ctx(audio_ctx);
        }
        let key = StateKey { audio_ctx, beam_size: opts.beam_size, token_timestamps: want_tokens };
        let reuse = std::env::var_os("VOCSCRIPT_NO_STATE_REUSE").is_none();
        let cached = if reuse {
            self.spare.try_lock().ok().and_then(|mut g| match g.take() {
                Some((k, s)) if k == key => Some(s),
                other => {
                    *g = other; // autres réglages : l'état reste en réserve, on en crée un neuf
                    None
                }
            })
        } else {
            None
        };
        let mut state = match cached {
            Some(s) => s,
            None => self.ctx.create_state().context("création de l'état whisper")?,
        };
        if let Some(cb) = hooks.progress {
            let mut cb = cb;
            params.set_progress_callback_safe(move |p: i32| cb(p));
        }
        if let Some(cb) = hooks.on_segment {
            let mut cb = cb;
            params.set_segment_callback_safe_lossy(move |d: whisper_rs::SegmentCallbackData| {
                cb(d.start_timestamp as f64 / 100.0, d.end_timestamp as f64 / 100.0, &d.text)
            });
        }
        if let Some(flag) = hooks.abort {
            params.set_abort_callback_safe(move || flag.load(Ordering::Relaxed));
        }
        let mut yield_ctx: Option<Box<YieldCtx>> =
            hooks.yield_flag.map(|flag| Box::new(YieldCtx { flag, yielded: false }));
        if let Some(y) = yield_ctx.as_mut() {
            // SAFETY : la boîte vit jusqu'à la fin de cette fonction, après `state.full`.
            unsafe {
                params.set_start_encoder_callback(Some(yield_at_window));
                params.set_start_encoder_callback_user_data(&mut **y as *mut YieldCtx as *mut std::ffi::c_void);
            }
        }

        state.full(params, audio).context("échec de la transcription whisper")?;
        // Cession : fin brute du dernier segment (avant les filtres), point de reprise.
        let stop_raw = if yield_ctx.as_ref().is_some_and(|y| y.yielded) {
            let n = state.full_n_segments();
            state.get_segment(n - 1).map(|s| s.end_timestamp() as f64 / 100.0)
        } else {
            None
        };

        let eot = self.ctx.token_eot();
        let mut segments = Vec::new();
        for seg in state.as_iter() {
            let text = seg.to_str_lossy().map(|c| c.into_owned()).unwrap_or_default();
            let no_speech = seg.no_speech_probability();
            if is_hallucination(&text, no_speech) {
                continue;
            }
            if opts.drop_annotations && is_annotation(&text) {
                continue;
            }
            let mut words: Vec<Word> = Vec::new();
            if want_tokens {
                for i in 0..seg.n_tokens() {
                    let Some(tok) = seg.get_token(i) else { continue };
                    if tok.token_id() >= eot {
                        continue;
                    }
                    let piece = tok.to_str_lossy().map(|c| c.into_owned()).unwrap_or_default();
                    if piece.is_empty() {
                        continue;
                    }
                    let d = tok.token_data();
                    let (mut t0, mut t1) = (d.t0 as f64 / 100.0, d.t1 as f64 / 100.0);
                    if self.dtw && d.t_dtw >= 0 {
                        // DTW : un instant par jeton ; la fin du mot est recalée plus bas
                        t0 = d.t_dtw as f64 / 100.0;
                        t1 = t0;
                    }
                    let starts_word = piece.starts_with(' ') || words.is_empty();
                    if starts_word {
                        words.push(Word { start: t0, end: t1, text: piece.trim_start().to_string(), prob: d.p });
                    } else if let Some(w) = words.last_mut() {
                        w.text.push_str(&piece);
                        w.end = t1.max(w.end);
                        w.prob = w.prob.min(d.p);
                    }
                }
                words.retain(|w| !w.text.trim().is_empty());
                if self.dtw {
                    // fin d'un mot = début du suivant (fin du segment pour le dernier)
                    let seg_end = seg.end_timestamp() as f64 / 100.0;
                    for i in 0..words.len() {
                        let next = words.get(i + 1).map(|w| w.start).unwrap_or(seg_end);
                        words[i].end = next.max(words[i].start);
                    }
                }
            }
            segments.push(Segment {
                start: seg.start_timestamp() as f64 / 100.0,
                end: seg.end_timestamp() as f64 / 100.0,
                text: text.trim().to_string(),
                speaker: None,
                words,
                no_speech_prob: no_speech,
                ..Default::default()
            });
        }
        super::drop_repeats(&mut segments);
        if let Some(m) = &vad_map {
            for s in segments.iter_mut() {
                s.start = m.map(s.start);
                s.end = m.map(s.end).max(s.start);
                for w in s.words.iter_mut() {
                    w.start = m.map(w.start);
                    w.end = m.map(w.end).max(w.start);
                }
            }
        }
        let language = whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(|s| s.to_string()).unwrap_or(lang);
        let stopped_at = stop_raw.map(|t| vad_map.as_ref().map_or(t, |m| m.map(t)));
        if reuse && let Ok(mut g) = self.spare.try_lock() {
            *g = Some((key, state)); // le plus récent : la prochaine prise lui ressemble souvent
        }
        Ok(AsrOutput { segments, language, stopped_at })
    }
}
