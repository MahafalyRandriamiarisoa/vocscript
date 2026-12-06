//! Diarisation : « qui parle ? » avec un seul micro.
//!
//! Segmentation pyannote 3.0 (tours de parole, chevauchements) + empreinte vocale de chaque tour +
//! regroupement, via sherpa-onnx (ONNX, sur le CPU, hors ligne). Les voix sont numérotées dans
//! l'ordre d'apparition ; celle qui ressemble à l'empreinte enregistrée de l'utilisateur
//! (`vocscript voix moi …`) devient « Moi ».
//!
//! Seule l'empreinte de l'utilisateur est gardée (un vecteur, pas d'audio) : celles des autres
//! voix ne servent qu'au regroupement et disparaissent avec le calcul.

use crate::asr::Segment;
use crate::audio::SAMPLE_RATE;
use crate::config::{base_dir, models_dir};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig,
    OfflineSpeakerSegmentationModelConfig, OfflineSpeakerSegmentationPyannoteModelConfig, SpeakerEmbeddingExtractor,
    SpeakerEmbeddingExtractorConfig,
};
use std::path::PathBuf;

pub struct DiarModel {
    pub file: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub desc: &'static str,
}

/// Segmentation pyannote 3.0 (MIT, CNRS), export ONNX de sherpa-onnx.
pub const SEGMENTATION: DiarModel = DiarModel {
    file: "pyannote-segmentation-3.0.onnx",
    url: "https://huggingface.co/csukuangfj/sherpa-onnx-pyannote-segmentation-3-0/resolve/main/model.onnx",
    sha256: "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
    desc: "tours de parole (pyannote 3.0)",
};

/// Empreintes rapides de la première passe (NVIDIA NeMo TitaNet-small) : elles ne servent qu'à
/// découper les tours, le regroupement est refait avec [`EMBEDDING`]. 2 fois plus rapide que
/// ResNet34 pour la même qualité finale (banc Simsamu).
pub const EMBEDDING_FAST: DiarModel = DiarModel {
    file: "nemo_en_titanet_small.onnx",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/nemo_en_titanet_small.onnx",
    sha256: "ad4a1802485d8b34c722d2a9d04249662f2ece5d28a7a039063ca22f515a789e",
    desc: "empreintes rapides (TitaNet-small)",
};

/// Empreintes du regroupement et de « Moi » : ERes2NetV2 (3D-Speaker, Apache 2.0). Mesuré sur
/// 21 conversations françaises à deux voix (Simsamu) : 3 % de mots attribués à la mauvaise voix,
/// contre 4,4 % avec WeSpeaker ResNet34 ; et sur une réunion de 40 min au micro du MacBook où
/// ResNet34 ne distinguait pas les deux voix (même grappe à 99 %), ERes2NetV2, TitaNet et CAM++
/// trouvent le même partage à 90 %.
pub const EMBEDDING: DiarModel = DiarModel {
    file: "3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common.onnx",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common.onnx",
    sha256: "bf1a75b9930474cf3389ef415e6e5d38ca96fea4a3a00f7e301d080a58ee2239",
    desc: "empreintes vocales (ERes2NetV2)",
};

pub const MODELS: [&DiarModel; 3] = [&SEGMENTATION, &EMBEDDING_FAST, &EMBEDDING];

/// Modèles des versions précédentes, supprimés au téléchargement des nouveaux.
const OBSOLETE: [&str; 1] = ["wespeaker_en_voxceleb_resnet34_LM.onnx"];

/// Décalage des fenêtres de segmentation (10 s), en fraction de fenêtre.
const WINDOW_SHIFT: f32 = 0.5;
/// Nombre de voix estimé (pas de `-n`) : deux grappes dont les empreintes moyennes (non centrées)
/// ont une similarité cosinus au-delà de ce seuil sont une seule voix. Calé sur 30 cas (monologues :
/// 0,84 à 0,91 ; deux voix distinctes : 0,26 à 0,76) : 28 nombres de voix justes sur 30.
pub const DEFAULT_THRESHOLD: f32 = 0.8;
/// Seuil de sherpa-onnx pour la première passe, volontairement sur-découpée : ses tours gardent
/// de bonnes frontières, mais son regroupement fusionne parfois deux voix proches (mesuré : un
/// tiers des conversations du banc Simsamu). Le regroupement est refait par [`regroup`].
const OVERSEG_THRESHOLD: f32 = 0.3;
/// Durée minimale d'un tour pour participer au regroupement (empreinte fiable).
const MIN_MEASURED_S: f64 = 1.0;
/// Durée minimale d'un tour pour recevoir sa propre empreinte (sinon : voix de ses semblables).
const MIN_EMBED_S: f64 = 0.3;
/// Part minimale du temps de parole pour qu'une grappe soit une voix (sinon : bruit, rires, toux,
/// rattachés à la voix la plus proche).
const MIN_SHARE: f64 = 0.1;
/// Les tours d'au moins `LONG_TURN_S` sont relus par fenêtres de `WIN_S` (pas `HOP_S`) : la
/// première passe y laisse souvent passer une réplique de l'autre voix.
const LONG_TURN_S: f64 = 3.0;
const WIN_S: f64 = 2.0;
const HOP_S: f64 = 2.0;
/// Nombre de voix maximal quand il est estimé.
const MAX_VOICES: usize = 8;
/// Similarité cosinus minimale entre une voix et l'empreinte « Moi », et avance minimale sur la
/// voix suivante. Mesuré (ERes2NetV2, Simsamu) : la même personne d'un enregistrement à l'autre
/// est retrouvée parmi deux voix 76 fois sur 76 si le micro est le même, au hasard sinon (voix
/// passée par un haut-parleur de téléphone) : le micro pèse autant que la voix.
pub const MOI_MIN_SIMILARITY: f32 = 0.45;
const MOI_MIN_MARGIN: f32 = 0.05;

pub fn model_path(m: &DiarModel) -> PathBuf {
    models_dir().join(m.file)
}

pub fn models_present() -> bool {
    MODELS.iter().all(|m| model_path(m).is_file())
}

/// Télécharge les trois modèles (≈ 113 Mo), empreintes SHA-256 vérifiées.
pub fn download_models(force: bool) -> Result<()> {
    for m in MODELS {
        let dest = model_path(m);
        if dest.is_file() && !force {
            eprintln!("déjà présent : {}", dest.display());
            continue;
        }
        crate::asr::models::download_to(m.url, &dest, Some(m.sha256))?;
    }
    for f in OBSOLETE {
        let p = models_dir().join(f);
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            eprintln!("ancien modèle supprimé : {}", p.display());
        }
    }
    Ok(())
}

/// Un tour de parole : voix `speaker` (0, 1, … dans l'ordre d'apparition) de `start` à `end` (s).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn {
    pub start: f64,
    pub end: f64,
    pub speaker: usize,
}

pub struct Diarizer {
    sd: OfflineSpeakerDiarization,
    emb: SpeakerEmbeddingExtractor,
    cfg: OfflineSpeakerDiarizationConfig,
}

impl Diarizer {
    pub fn load(threads: usize) -> Result<Self> {
        let threads = std::env::var("VOCSCRIPT_DIAR_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(threads);
        // 4 au plus : au-delà, onnxruntime déborde sur les cœurs basse consommation et ralentit
        // tout (mesuré sur M3 : 8 threads plus lents qu'un seul)
        let threads = threads.clamp(1, 4) as i32;
        for m in MODELS {
            if !model_path(m).is_file() {
                bail!("modèle de diarisation absent ({}) : `vocscript models download diarisation`", m.desc);
            }
        }
        let path = |m: &DiarModel| Some(model_path(m).display().to_string());
        // réglages d'essai (banc de mesure), sans effet en usage normal
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let shift: f32 = env("VOCSCRIPT_DIAR_SHIFT").and_then(|v| v.parse().ok()).unwrap_or(WINDOW_SHIFT);
        let provider = Some(env("VOCSCRIPT_DIAR_PROVIDER").unwrap_or_else(|| "cpu".into()));
        let fast_cfg = SpeakerEmbeddingExtractorConfig {
            model: env("VOCSCRIPT_DIAR_EMB").or_else(|| path(&EMBEDDING_FAST)),
            num_threads: threads.max(1),
            provider: provider.clone(),
            ..Default::default()
        };
        let emb_cfg = SpeakerEmbeddingExtractorConfig {
            model: env("VOCSCRIPT_DIAR_EMB2").or_else(|| path(&EMBEDDING)),
            num_threads: threads.max(1),
            provider,
            ..Default::default()
        };
        let cfg = OfflineSpeakerDiarizationConfig {
            segmentation: OfflineSpeakerSegmentationModelConfig {
                pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                    model: path(&SEGMENTATION),
                    window_shift_ratio: shift,
                },
                num_threads: threads.max(1),
                ..Default::default()
            },
            embedding: fast_cfg,
            clustering: FastClusteringConfig {
                num_clusters: -1,
                threshold: OVERSEG_THRESHOLD,
                compute_confidence: false,
            },
            min_duration_on: env("VOCSCRIPT_DIAR_MIN_ON").and_then(|v| v.parse().ok()).unwrap_or(0.3),
            min_duration_off: env("VOCSCRIPT_DIAR_MIN_OFF").and_then(|v| v.parse().ok()).unwrap_or(0.5),
        };
        let sd = OfflineSpeakerDiarization::create(&cfg).ok_or_else(|| anyhow!("diarisation : modèles illisibles"))?;
        let emb =
            SpeakerEmbeddingExtractor::create(&emb_cfg).ok_or_else(|| anyhow!("empreintes : modèle illisible"))?;
        if sd.sample_rate() != SAMPLE_RATE as i32 {
            bail!("diarisation : fréquence inattendue ({} Hz)", sd.sample_rate());
        }
        Ok(Self { sd, emb, cfg })
    }

    /// Tours de parole de `samples` (16 kHz mono). `speakers` : nombre de voix s'il est connu,
    /// sinon estimé par le seuil `threshold` (plus bas = plus de voix).
    pub fn turns(&mut self, samples: &[f32], speakers: Option<usize>, threshold: Option<f32>) -> Result<Vec<Turn>> {
        // VOCSCRIPT_DIAR_RAW : regroupement de sherpa-onnx seul (ancienne méthode, pour comparer)
        let raw_mode = std::env::var_os("VOCSCRIPT_DIAR_RAW").is_some();
        if raw_mode {
            self.cfg.clustering.num_clusters = speakers.map(|n| n.max(1) as i32).unwrap_or(-1);
            self.cfg.clustering.threshold = threshold.unwrap_or(DEFAULT_THRESHOLD);
        } else {
            self.cfg.clustering.num_clusters = -1;
            self.cfg.clustering.threshold = OVERSEG_THRESHOLD;
        }
        self.sd.set_config(&self.cfg);
        let r = self.sd.process(samples).ok_or_else(|| anyhow!("diarisation : échec du calcul"))?;
        let fine: Vec<Turn> = r
            .sort_by_start_time()
            .into_iter()
            .map(|s| Turn { start: s.start as f64, end: s.end as f64, speaker: s.speaker.max(0) as usize })
            .collect();
        if raw_mode {
            return Ok(renumber(fine));
        }
        Ok(self.regroup(samples, &fine, speakers, threshold.unwrap_or(DEFAULT_THRESHOLD)))
    }

    /// Refait le regroupement des tours `fine` (première passe sur-découpée) :
    /// 1. empreinte de chaque tour (moyenne de ses fenêtres pour les longs tours) ;
    /// 2. centrage : on retire l'empreinte moyenne de l'enregistrement, la part commune (micro,
    ///    pièce, bruit) qui rapproche toutes les voix d'un même enregistrement ;
    /// 3. regroupement hiérarchique (UPGMA) ; voix = grappes d'au moins [`MIN_SHARE`] du temps
    ///    de parole, chaque tour va au centre le plus proche ;
    /// 4. les longs tours sont relus fenêtre par fenêtre et coupés aux changements de voix.
    fn regroup(&self, samples: &[f32], fine: &[Turn], speakers: Option<usize>, same_voice: f32) -> Vec<Turn> {
        let sr = SAMPLE_RATE as f64;
        let clip = |a: f64, b: f64| {
            let i = ((a * sr) as usize).min(samples.len());
            &samples[i..((b * sr) as usize).clamp(i, samples.len())]
        };
        // 1. empreintes
        let mut wins: Vec<Vec<(f64, Vec<f32>)>> = Vec::with_capacity(fine.len());
        let mut embs: Vec<Option<Vec<f32>>> = Vec::with_capacity(fine.len());
        for t in fine {
            let d = t.end - t.start;
            let mut w = Vec::new();
            if d >= LONG_TURN_S {
                let mut s = t.start;
                while s + WIN_S <= t.end + 1e-6 {
                    if let Some(e) = self.embedding(clip(s, s + WIN_S)) {
                        w.push((s, e));
                    }
                    s += HOP_S;
                }
            }
            let e = if w.len() >= 2 {
                Some(mean_dir(w.iter().map(|(_, e)| e.as_slice())))
            } else if d >= MIN_EMBED_S {
                self.embedding(clip(t.start, t.end))
            } else {
                None
            };
            wins.push(if w.len() >= 2 { w } else { Vec::new() });
            embs.push(e);
        }
        let measured: Vec<usize> =
            (0..fine.len()).filter(|&i| embs[i].is_some() && fine[i].end - fine[i].start >= MIN_MEASURED_S).collect();
        if measured.len() < 2 {
            return renumber(fine.iter().map(|t| Turn { speaker: 0, ..*t }).collect());
        }
        // 2. centrage (moyenne pondérée par la durée)
        let dim = embs[measured[0]].as_ref().map(|e| e.len()).unwrap_or(0);
        let mut mu = vec![0f32; dim];
        let mut tot = 0.0f64;
        for &i in &measured {
            let w = (fine[i].end - fine[i].start) as f32;
            if let Some(e) = &embs[i] {
                mu.iter_mut().zip(e).for_each(|(m, v)| *m += w * v);
            }
            tot += fine[i].end - fine[i].start;
        }
        mu.iter_mut().for_each(|m| *m /= tot as f32);
        let centered = |e: &[f32]| normalize(e.iter().zip(&mu).map(|(v, m)| v - m).collect());
        let x: Vec<Vec<f32>> = measured.iter().map(|&i| centered(embs[i].as_deref().unwrap_or(&[]))).collect();
        let raw: Vec<&[f32]> = measured.iter().map(|&i| embs[i].as_deref().unwrap_or(&[])).collect();
        let dur: Vec<f64> = measured.iter().map(|&i| fine[i].end - fine[i].start).collect();
        let n = x.len();
        // 3. regroupement
        let merges = upgma(&x);
        // la plus petite coupe qui donne k grappes « pleines » : les petites grappes (bruits,
        // voix trop courtes) ne prennent pas la place d'une vraie voix
        let partition = |k: usize| -> Option<(Vec<usize>, Vec<usize>)> {
            for c in k..=n.min(40) {
                let lab = cut(n, &merges, |i, _| i < n - c);
                let r = ranked(&lab, &dur);
                let big: Vec<usize> = r.iter().filter(|(_, d)| *d >= MIN_SHARE * tot).map(|(c, _)| *c).collect();
                if big.len() >= k {
                    return Some((lab, big[..k].to_vec()));
                }
            }
            None
        };
        let (lab, voices) = match speakers {
            Some(k) => {
                let k = k.clamp(1, n);
                partition(k).unwrap_or_else(|| {
                    let lab = cut(n, &merges, |i, _| i < n - k);
                    let r = ranked(&lab, &dur);
                    (lab, r.iter().take(k).map(|(c, _)| *c).collect())
                })
            }
            None => {
                // le plus grand nombre de voix dont les empreintes moyennes (non centrées) restent
                // nettement différentes deux à deux
                let mut best = (vec![0usize; n], vec![0usize]);
                for k in 2..=MAX_VOICES.min(n) {
                    let Some((lab, voices)) = partition(k) else { break };
                    let means: Vec<Vec<f32>> =
                        voices.iter().map(|&c| mean_dir((0..n).filter(|&i| lab[i] == c).map(|i| raw[i]))).collect();
                    let closest = (0..k)
                        .flat_map(|a| ((a + 1)..k).map(move |b| (a, b)))
                        .map(|(a, b)| cosine(&means[a], &means[b]))
                        .fold(f32::MIN, f32::max);
                    if closest >= same_voice {
                        break;
                    }
                    best = (lab, voices);
                }
                best
            }
        };
        let nearest = |e: &[f32], centers: &[Vec<f32>]| -> usize {
            (0..centers.len()).max_by(|&a, &b| cosine(e, &centers[a]).total_cmp(&cosine(e, &centers[b]))).unwrap_or(0)
        };
        let centers0: Vec<Vec<f32>> =
            voices.iter().map(|&c| mean_dir((0..n).filter(|&i| lab[i] == c).map(|i| x[i].as_slice()))).collect();
        let own: Vec<Option<usize>> =
            embs.iter().map(|e| e.as_deref().map(|e| nearest(&centered(e), &centers0))).collect();
        // centres réestimés sur l'attribution des tours mesurés (servent aux fenêtres)
        let centers: Vec<Vec<f32>> = (0..centers0.len())
            .map(|k| {
                let mine: Vec<Vec<f32>> = measured
                    .iter()
                    .filter(|&&i| own[i] == Some(k))
                    .map(|&i| centered(embs[i].as_deref().unwrap_or(&[])))
                    .collect();
                if mine.is_empty() { centers0[k].clone() } else { mean_dir(mine.iter().map(|v| v.as_slice())) }
            })
            .collect();
        // 4. attribution, longs tours coupés aux changements de voix
        let mut out: Vec<Turn> = Vec::with_capacity(fine.len());
        for (i, t) in fine.iter().enumerate() {
            let speaker = own[i].unwrap_or_else(|| {
                // tour trop court pour une empreinte : la voix majoritaire des tours que la première
                // passe a mis dans la même grappe, sinon celle du tour mesuré le plus proche
                let mut votes = vec![0usize; centers.len()];
                for (j, o) in own.iter().enumerate() {
                    if let Some(v) = o
                        && fine[j].speaker == t.speaker
                    {
                        votes[*v] += 1;
                    }
                }
                match votes.iter().enumerate().max_by_key(|(_, c)| **c) {
                    Some((v, c)) if *c > 0 => v,
                    _ => (0..fine.len())
                        .filter(|&j| own[j].is_some())
                        .min_by(|&a, &b| (fine[a].start - t.start).abs().total_cmp(&(fine[b].start - t.start).abs()))
                        .and_then(|j| own[j])
                        .unwrap_or(0),
                }
            });
            if wins[i].is_empty() || centers.len() < 2 {
                out.push(Turn { speaker, ..*t });
                continue;
            }
            let mut l: Vec<usize> = wins[i].iter().map(|(_, e)| nearest(&centered(e), &centers)).collect();
            // une fenêtre isolée prend la voix de ses deux voisines
            for j in 1..l.len().saturating_sub(1) {
                if l[j - 1] == l[j + 1] && l[j] != l[j - 1] {
                    l[j] = l[j - 1];
                }
            }
            let mut start = t.start;
            for j in 1..l.len() {
                if l[j] != l[j - 1] {
                    let cut_at = wins[i][j].0 + WIN_S / 2.0 - HOP_S / 2.0;
                    out.push(Turn { start, end: cut_at, speaker: l[j - 1] });
                    start = cut_at;
                }
            }
            out.push(Turn { start, end: t.end, speaker: *l.last().unwrap_or(&speaker) });
        }
        renumber(out)
    }

    /// Empreinte vocale d'un extrait (≥ 1 s environ), normalisée.
    pub fn embedding(&self, samples: &[f32]) -> Option<Vec<f32>> {
        let st = self.emb.create_stream()?;
        st.accept_waveform(SAMPLE_RATE as i32, samples);
        st.input_finished();
        if !self.emb.is_ready(&st) {
            return None;
        }
        self.emb.compute(&st).map(normalize)
    }

    /// Empreinte moyenne de chaque voix, calculée sur ses tours les plus longs (≤ 90 s cumulées).
    pub fn voice_prints(&self, samples: &[f32], turns: &[Turn]) -> Vec<(usize, Vec<f32>, f64)> {
        let n = turns.iter().map(|t| t.speaker + 1).max().unwrap_or(0);
        let sr = SAMPLE_RATE as f64;
        let mut out = Vec::new();
        for sp in 0..n {
            let mut mine: Vec<&Turn> = turns.iter().filter(|t| t.speaker == sp && t.end - t.start >= 1.5).collect();
            mine.sort_by(|a, b| (b.end - b.start).total_cmp(&(a.end - a.start)));
            let (mut acc, mut used, mut k) = (Vec::<f32>::new(), 0.0, 0usize);
            for t in mine {
                if used >= 90.0 {
                    break;
                }
                let (a, b) = ((t.start * sr) as usize, ((t.end * sr) as usize).min(samples.len()));
                if b <= a {
                    continue;
                }
                if let Some(e) = self.embedding(&samples[a..b]) {
                    if acc.is_empty() {
                        acc = vec![0.0; e.len()];
                    }
                    for (x, y) in acc.iter_mut().zip(&e) {
                        *x += *y;
                    }
                    k += 1;
                    used += t.end - t.start;
                }
            }
            if k > 0 {
                out.push((sp, normalize(acc), used));
            }
        }
        out
    }
}

/// Voix renumérotées dans l'ordre de leur première prise de parole.
fn renumber(mut turns: Vec<Turn>) -> Vec<Turn> {
    turns.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut map: Vec<usize> = Vec::new();
    for t in &mut turns {
        let i = match map.iter().position(|&s| s == t.speaker) {
            Some(i) => i,
            None => {
                map.push(t.speaker);
                map.len() - 1
            }
        };
        t.speaker = i;
    }
    turns
}

fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

/// Direction moyenne (somme normalisée) de vecteurs.
fn mean_dir<'a>(v: impl Iterator<Item = &'a [f32]>) -> Vec<f32> {
    let mut acc: Vec<f32> = Vec::new();
    for e in v {
        if acc.is_empty() {
            acc = vec![0.0; e.len()];
        }
        acc.iter_mut().zip(e).for_each(|(a, x)| *a += x);
    }
    normalize(acc)
}

/// Grappes (étiquettes `lab`) triées par durée cumulée décroissante.
fn ranked(lab: &[usize], dur: &[f64]) -> Vec<(usize, f64)> {
    let k = lab.iter().max().map(|m| m + 1).unwrap_or(0);
    let mut d = vec![0.0f64; k];
    for (i, &l) in lab.iter().enumerate() {
        d[l] += dur[i];
    }
    let mut r: Vec<(usize, f64)> = d.into_iter().enumerate().collect();
    r.sort_by(|a, b| b.1.total_cmp(&a.1));
    r
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut d, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        d += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { d / (na.sqrt() * nb.sqrt()) }
}

// ---------------------------------------------------------------------------
// Regroupement hiérarchique des tours (UPGMA, distance cosinus)
// ---------------------------------------------------------------------------

/// Fusions d'un regroupement hiérarchique « moyenne » (UPGMA) sur la distance cosinus, par la
/// chaîne des plus proches voisins (O(n²)). Chaque fusion `(a, b, d)` réunit les grappes dont `a`
/// et `b` sont les représentants ; triées par distance croissante, elles reconstruisent la
/// hiérarchie (UPGMA est réductible).
fn upgma(x: &[Vec<f32>]) -> Vec<(usize, usize, f32)> {
    let n = x.len();
    if n < 2 {
        return vec![];
    }
    let mut d = vec![0f32; n * n];
    for i in 0..n {
        for j in (i + 1)..n {
            let v = 1.0 - cosine(&x[i], &x[j]);
            d[i * n + j] = v;
            d[j * n + i] = v;
        }
    }
    let mut size = vec![1usize; n];
    let mut active = vec![true; n];
    let mut merges = Vec::with_capacity(n - 1);
    let mut chain: Vec<usize> = Vec::new();
    while merges.len() < n - 1 {
        if chain.is_empty() {
            chain.push(active.iter().position(|&a| a).unwrap());
        }
        let a = *chain.last().unwrap();
        let prev = if chain.len() >= 2 { Some(chain[chain.len() - 2]) } else { None };
        // plus proche voisin actif de a (le précédent de la chaîne en cas d'égalité)
        let mut best = prev.unwrap_or(usize::MAX);
        let mut bd = prev.map(|p| d[a * n + p]).unwrap_or(f32::INFINITY);
        for k in 0..n {
            if active[k] && k != a && d[a * n + k] < bd {
                bd = d[a * n + k];
                best = k;
            }
        }
        if Some(best) == prev {
            chain.pop();
            chain.pop();
            let (i, j) = (a.min(best), a.max(best));
            merges.push((i, j, bd));
            // j absorbé dans i (formule de Lance-Williams pour la moyenne)
            let (si, sj) = (size[i] as f32, size[j] as f32);
            for k in 0..n {
                if active[k] && k != i && k != j {
                    let v = (si * d[i * n + k] + sj * d[j * n + k]) / (si + sj);
                    d[i * n + k] = v;
                    d[k * n + i] = v;
                }
            }
            size[i] += size[j];
            active[j] = false;
        } else {
            chain.push(best);
        }
    }
    merges.sort_by(|a, b| a.2.total_cmp(&b.2));
    merges
}

/// Étiquettes (0..k) des `n` feuilles après les fusions retenues par `keep`.
fn cut(n: usize, merges: &[(usize, usize, f32)], keep: impl Fn(usize, f32) -> bool) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    for (m, &(a, b, dist)) in merges.iter().enumerate() {
        if !keep(m, dist) {
            break;
        }
        let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
        parent[rb] = ra;
    }
    let mut ids: Vec<usize> = Vec::new();
    (0..n)
        .map(|i| {
            let r = root(&mut parent, i);
            match ids.iter().position(|&x| x == r) {
                Some(p) => p,
                None => {
                    ids.push(r);
                    ids.len() - 1
                }
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Empreinte « Moi »
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VoicePrint {
    /// Modèle d'empreinte qui l'a produite (une empreinte d'un autre modèle n'est pas comparable).
    pub model: String,
    pub embedding: Vec<f32>,
    /// Secondes de parole qui ont servi à la calculer.
    pub seconds: f64,
    pub updated: String,
}

pub fn moi_path() -> PathBuf {
    base_dir().join("voix").join("moi.json")
}

pub fn load_moi() -> Option<VoicePrint> {
    let v: VoicePrint = serde_json::from_str(&std::fs::read_to_string(moi_path()).ok()?).ok()?;
    (v.model == EMBEDDING.file && !v.embedding.is_empty()).then_some(v)
}

/// Enregistre (ou affine, moyenne pondérée par la durée) l'empreinte de l'utilisateur.
pub fn save_moi(embedding: &[f32], seconds: f64, replace: bool) -> Result<VoicePrint> {
    let old = if replace { None } else { load_moi() };
    let (emb, secs) = match old {
        Some(o) if o.embedding.len() == embedding.len() => {
            let tot = o.seconds + seconds;
            let mix: Vec<f32> = o
                .embedding
                .iter()
                .zip(embedding)
                .map(|(a, b)| (a * o.seconds as f32 + b * seconds as f32) / tot as f32)
                .collect();
            (normalize(mix), tot)
        }
        _ => (normalize(embedding.to_vec()), seconds),
    };
    let v = VoicePrint { model: EMBEDDING.file.into(), embedding: emb, seconds: secs, updated: crate::store::now() };
    let p = moi_path();
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, serde_json::to_string(&v)?).with_context(|| format!("écriture de {}", p.display()))?;
    Ok(v)
}

// ---------------------------------------------------------------------------
// Noms et attribution aux segments
// ---------------------------------------------------------------------------

/// Noms des voix : « Moi » pour celle qui ressemble à l'empreinte (si elle existe), puis
/// « Interlocuteur » s'il ne reste qu'une voix, sinon « Voix 1 », « Voix 2 »…
pub fn names(n: usize, moi: Option<usize>) -> Vec<String> {
    let others = n - usize::from(moi.is_some_and(|m| m < n));
    let mut k = 0;
    (0..n)
        .map(|i| {
            if Some(i) == moi {
                "Moi".to_string()
            } else if moi.is_some() && others == 1 {
                "Interlocuteur".to_string()
            } else {
                k += 1;
                format!("Voix {k}")
            }
        })
        .collect()
}

/// La voix la plus proche de l'empreinte « Moi », si elle l'est assez et nettement plus que les
/// autres (dans le doute, pas de « Moi » : mieux vaut « Voix 2 » qu'un « Moi » faux).
pub fn find_moi(prints: &[(usize, Vec<f32>, f64)], moi: &VoicePrint) -> Option<(usize, f32)> {
    let mut sims: Vec<(usize, f32)> = prints.iter().map(|(sp, e, _)| (*sp, cosine(e, &moi.embedding))).collect();
    sims.sort_by(|a, b| b.1.total_cmp(&a.1));
    let best = *sims.first()?;
    let margin = sims.get(1).map(|s| best.1 - s.1).unwrap_or(f32::INFINITY);
    (best.1 >= MOI_MIN_SIMILARITY && margin >= MOI_MIN_MARGIN).then_some(best)
}

/// Voix à l'instant `t` : le tour le plus court qui le contient. Les longs tours débordent sur
/// les répliques courtes de l'autre voix (pauses de moins de 0,5 s recollées) : la réplique
/// l'emporte. Sinon le tour le plus proche à moins d'1 s.
fn speaker_at(turns: &[Turn], t: f64) -> Option<usize> {
    if let Some(tt) = turns
        .iter()
        .filter(|x| x.start <= t && t <= x.end)
        .min_by(|a, b| (a.end - a.start).total_cmp(&(b.end - b.start)))
    {
        return Some(tt.speaker);
    }
    turns
        .iter()
        .map(|x| (x.speaker, if t < x.start { x.start - t } else { t - x.end }))
        .filter(|(_, d)| *d <= 1.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(s, _)| s)
}

/// Voix majoritaire sur [a, b], instant par instant (pas de 50 ms) avec la règle de [`speaker_at`].
fn majority(turns: &[Turn], a: f64, b: f64) -> Option<usize> {
    let near: Vec<Turn> = turns.iter().filter(|t| t.start <= b && t.end >= a).copied().collect();
    let n = turns.iter().map(|t| t.speaker + 1).max().unwrap_or(0);
    let mut acc = vec![0usize; n];
    let mut t = a + 0.025;
    while t < b {
        if let Some(sp) = near
            .iter()
            .filter(|x| x.start <= t && t <= x.end)
            .min_by(|x, y| (x.end - x.start).total_cmp(&(y.end - y.start)))
            .map(|x| x.speaker)
        {
            acc[sp] += 1;
        }
        t += 0.05;
    }
    match acc.iter().enumerate().max_by_key(|(_, c)| **c) {
        Some((i, c)) if *c > 0 => Some(i),
        _ => speaker_at(turns, (a + b) / 2.0),
    }
}

/// Une réplique plus courte (en mots) est recollée à sa voisine : en dessous, l'horodatage des
/// mots ne suffit plus à trancher (banc Simsamu : 2 mots = le meilleur compromis).
const MIN_WORDS: usize = 2;

/// Attribue une voix à chaque segment. Un segment qui enjambe un changement de voix est coupé aux
/// horodatages de ses mots ; un morceau de moins de [`MIN_WORDS`] mots rejoint son voisin.
pub fn assign(segments: Vec<Segment>, turns: &[Turn], names: &[String]) -> Vec<Segment> {
    let name = |i: usize| names.get(i).cloned().unwrap_or_else(|| format!("Voix {}", i + 1));
    let mut out: Vec<Segment> = Vec::with_capacity(segments.len());
    for s in segments {
        if turns.is_empty() {
            out.push(s);
            continue;
        }
        if s.words.is_empty() {
            let mut s = s;
            let sp = majority(turns, s.start, s.end)
                .or_else(|| out.last().and_then(|p| names.iter().position(|n| Some(n) == p.speaker.as_ref())));
            s.speaker = sp.map(name);
            out.push(s);
            continue;
        }
        // voix de chaque mot (un mot hors de tout tour prend celle du précédent)
        let mut labs: Vec<Option<usize>> = s.words.iter().map(|w| speaker_at(turns, (w.start + w.end) / 2.0)).collect();
        let first = labs.iter().flatten().next().copied();
        let mut prev = first;
        for l in labs.iter_mut() {
            if l.is_none() {
                *l = prev;
            }
            prev = *l;
        }
        let mut groups: Vec<(Option<usize>, Vec<crate::asr::Word>)> = Vec::new();
        for (w, l) in s.words.iter().zip(labs) {
            match groups.last_mut() {
                Some((g, ws)) if *g == l => ws.push(w.clone()),
                _ => groups.push((l, vec![w.clone()])),
            }
        }
        // petits morceaux recollés (au précédent, sinon au suivant), puis voisins identiques fusionnés
        while groups.len() > 1 {
            let Some(i) = groups.iter().position(|(_, ws)| ws.len() < MIN_WORDS) else { break };
            let (_, ws) = groups.remove(i);
            if i > 0 {
                groups[i - 1].1.extend(ws);
            } else {
                groups[0].1.splice(0..0, ws);
            }
            let mut k = 0;
            while k + 1 < groups.len() {
                if groups[k].0 == groups[k + 1].0 {
                    let (_, next) = groups.remove(k + 1);
                    groups[k].1.extend(next);
                } else {
                    k += 1;
                }
            }
        }
        if groups.len() == 1 {
            let mut s = s;
            s.speaker = groups[0].0.or_else(|| majority(turns, s.start, s.end)).map(name);
            out.push(s);
            continue;
        }
        for (sp, ws) in groups {
            let text = ws.iter().map(|w| w.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
            out.push(Segment {
                start: ws.first().map(|w| w.start).unwrap_or(s.start),
                end: ws.last().map(|w| w.end).unwrap_or(s.end),
                text,
                speaker: sp.map(name),
                words: ws,
                no_speech_prob: s.no_speech_prob,
                ..Default::default()
            });
        }
    }
    out
}

/// Diarisation complète : tours, « Moi » éventuel, attribution. Renvoie les segments étiquetés et
/// un résumé lisible (« 2 voix : Moi 61 %, Interlocuteur 39 % »).
pub fn label(
    d: &mut Diarizer,
    samples: &[f32],
    segments: Vec<Segment>,
    speakers: Option<usize>,
    threshold: Option<f32>,
) -> Result<(Vec<Segment>, String)> {
    let turns = d.turns(samples, speakers, threshold)?;
    let n = turns.iter().map(|t| t.speaker + 1).max().unwrap_or(0);
    if n == 0 {
        return Ok((segments, "aucune voix détectée".into()));
    }
    let moi = load_moi().and_then(|m| find_moi(&d.voice_prints(samples, &turns), &m).map(|(i, _)| i));
    let names = names(n, moi);
    let mut talk = vec![0.0f64; n];
    for t in &turns {
        talk[t.speaker] += t.end - t.start;
    }
    let tot: f64 = talk.iter().sum::<f64>().max(1e-9);
    let summary = format!(
        "{n} voix : {}",
        names.iter().zip(&talk).map(|(nm, s)| format!("{nm} {:.0} %", 100.0 * s / tot)).collect::<Vec<_>>().join(", ")
    );
    Ok((assign(segments, &turns, &names), summary))
}

/// Après une nouvelle diarisation d'un transcript déjà étiqueté : un passage corrigé à la main
/// garde sa voix, et chaque groupe reprend le nom qu'il recouvre en majorité (« Alice »,
/// « Moi », ou le même numéro qu'avant). Une relance ne défait donc pas les corrections du hub.
pub fn carry_labels(old: &[Segment], new: &mut [Segment]) {
    use std::collections::{HashMap, HashSet};
    let overlap = |a: &Segment, b: &Segment| (a.end.min(b.end) - a.start.max(b.start)).max(0.0);
    let mut size: HashMap<String, f64> = HashMap::new();
    let mut votes: HashMap<(String, String), f64> = HashMap::new();
    let mut manual: Vec<Option<String>> = vec![None; new.len()];
    let mut j0 = 0;
    for (k, n) in new.iter().enumerate() {
        while j0 < old.len() && old[j0].end <= n.start {
            j0 += 1;
        }
        let mut by_manual: HashMap<&str, f64> = HashMap::new();
        for o in old[j0..].iter().take_while(|o| o.start < n.end) {
            let (Some(name), d) = (o.speaker.as_deref(), overlap(o, n)) else { continue };
            if let Some(lab) = &n.speaker {
                *votes.entry((lab.clone(), name.to_string())).or_default() += d;
            }
            if o.speaker_manual {
                *by_manual.entry(name).or_default() += d;
            }
        }
        if let Some(lab) = &n.speaker {
            *size.entry(lab.clone()).or_default() += (n.end - n.start).max(0.0);
        }
        let len = (n.end - n.start).max(1e-6);
        manual[k] = by_manual.into_iter().filter(|(_, d)| *d > 0.5 * len).map(|(s, _)| s.to_string()).next();
    }
    let mut v: Vec<((String, String), f64)> = votes.into_iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut map: HashMap<String, String> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    for ((lab, name), d) in v {
        if !map.contains_key(&lab) && !taken.contains(&name) && d > 0.5 * size[&lab] {
            taken.insert(name.clone());
            map.insert(lab, name);
        }
    }
    // un groupe resté sans nom dont l'étiquette revient à un autre reçoit un numéro libre
    let mut labels: Vec<String> = size.into_keys().collect();
    labels.sort();
    let kept: HashSet<String> =
        labels.iter().filter(|l| !map.contains_key(*l) && !taken.contains(*l)).cloned().collect();
    for lab in &labels {
        if !map.contains_key(lab) && taken.contains(lab) {
            let fresh = (1..).map(|k| format!("Voix {k}")).find(|x| !taken.contains(x) && !kept.contains(x)).unwrap();
            taken.insert(fresh.clone());
            map.insert(lab.clone(), fresh);
        }
    }
    for (n, m) in new.iter_mut().zip(manual) {
        match m {
            Some(name) => {
                n.speaker = Some(name);
                n.speaker_manual = true;
            }
            None => {
                if let Some(to) = n.speaker.as_ref().and_then(|l| map.get(l)) {
                    n.speaker = Some(to.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::Word;

    #[test]
    fn carry_labels_keeps_corrections_and_names() {
        let lab = |a: f64, b: f64, s: &str, manual: bool| Segment {
            start: a,
            end: b,
            speaker: Some(s.into()),
            speaker_manual: manual,
            ..Default::default()
        };
        // avant : Alice nommé, une réplique corrigée à la main en « Moi »
        let old = vec![
            lab(0.0, 10.0, "Alice", false),
            lab(10.0, 12.0, "Moi", true),
            lab(12.0, 20.0, "Moi", false),
            lab(20.0, 30.0, "Alice", false),
        ];
        // relance : numéros inversés, et la réplique corrigée retombe chez l'autre voix
        let mut new = vec![
            lab(0.0, 10.0, "Voix 2", false),
            lab(10.0, 12.0, "Voix 2", false),
            lab(12.0, 20.0, "Voix 1", false),
            lab(20.0, 30.0, "Voix 2", false),
        ];
        carry_labels(&old, &mut new);
        let got: Vec<_> = new.iter().map(|s| (s.speaker.clone().unwrap(), s.speaker_manual)).collect();
        assert_eq!(
            got,
            vec![("Alice".into(), false), ("Moi".into(), true), ("Moi".into(), false), ("Alice".into(), false)]
        );
        // un groupe sans majorité dont le nom est pris par un autre change de numéro
        let old =
            vec![lab(0.0, 10.0, "Voix 1", false), lab(10.0, 20.0, "Voix 3", false), lab(20.0, 30.0, "Voix 2", false)];
        let mut new =
            vec![lab(0.0, 10.0, "Voix 2", false), lab(10.0, 20.0, "Voix 1", false), lab(20.0, 30.0, "Voix 1", false)];
        carry_labels(&old, &mut new);
        let got: Vec<_> = new.iter().map(|s| s.speaker.clone().unwrap()).collect();
        assert_eq!(got[0], "Voix 1");
        assert_ne!(got[1], "Voix 1");
        assert_eq!(got[1], got[2]);
    }

    fn seg(a: f64, b: f64, text: &str) -> Segment {
        Segment { start: a, end: b, text: text.into(), ..Default::default() }
    }

    #[test]
    fn renumbers_by_first_appearance() {
        let t = renumber(vec![
            Turn { start: 5.0, end: 6.0, speaker: 0 },
            Turn { start: 0.0, end: 4.0, speaker: 3 },
            Turn { start: 7.0, end: 8.0, speaker: 3 },
        ]);
        assert_eq!(t.iter().map(|t| t.speaker).collect::<Vec<_>>(), vec![0, 1, 0]);
    }

    #[test]
    fn names_with_and_without_moi() {
        assert_eq!(names(2, None), vec!["Voix 1", "Voix 2"]);
        assert_eq!(names(2, Some(1)), vec!["Interlocuteur", "Moi"]);
        assert_eq!(names(3, Some(0)), vec!["Moi", "Voix 1", "Voix 2"]);
    }

    #[test]
    fn assigns_by_overlap_and_splits_on_words() {
        let turns = vec![Turn { start: 0.0, end: 4.0, speaker: 0 }, Turn { start: 4.2, end: 9.0, speaker: 1 }];
        let w = |a: f64, b: f64, t: &str| Word { start: a, end: b, text: t.into(), prob: 1.0 };
        let mut s = seg(2.0, 6.0, " Tu viens ? Oui j'arrive.");
        s.words = vec![w(2.0, 2.5, " Tu"), w(2.5, 3.0, " viens ?"), w(4.5, 5.0, " Oui"), w(5.0, 6.0, " j'arrive.")];
        let names = vec!["A".to_string(), "B".to_string()];
        let out = assign(vec![seg(0.5, 3.5, " Bonjour."), s, seg(7.0, 8.0, " Bien.")], &turns, &names);
        let got: Vec<(String, String)> =
            out.iter().map(|s| (s.speaker.clone().unwrap(), s.text.trim().to_string())).collect();
        assert_eq!(
            got,
            vec![
                ("A".into(), "Bonjour.".into()),
                ("A".into(), "Tu viens ?".into()),
                ("B".into(), "Oui j'arrive.".into()),
                ("B".into(), "Bien.".into())
            ]
        );
    }

    #[test]
    fn short_reply_inside_long_turn_wins() {
        let turns = vec![Turn { start: 0.0, end: 30.0, speaker: 0 }, Turn { start: 12.0, end: 14.5, speaker: 1 }];
        let names = vec!["A".to_string(), "B".to_string()];
        let out = assign(
            vec![seg(5.0, 9.0, " Long."), seg(12.2, 14.4, " Non, mais."), seg(15.0, 18.0, " Bref.")],
            &turns,
            &names,
        );
        let sp: Vec<&str> = out.iter().map(|s| s.speaker.as_deref().unwrap()).collect();
        assert_eq!(sp, vec!["A", "B", "A"]);
    }

    #[test]
    fn upgma_finds_two_groups() {
        // deux groupes de directions proches, plus un point isolé
        let x = vec![
            vec![1.0, 0.0, 0.0],
            vec![0.95, 0.1, 0.0],
            vec![0.0, 1.0, 0.0],
            vec![0.1, 0.9, 0.05],
            vec![0.9, 0.05, 0.1],
            vec![0.0, 0.0, 1.0],
        ];
        let m = upgma(&x);
        assert_eq!(m.len(), 5);
        assert!(m.windows(2).all(|w| w[0].2 <= w[1].2));
        let lab = cut(x.len(), &m, |i, _| i < x.len() - 3);
        assert_eq!(lab[0], lab[1]);
        assert_eq!(lab[0], lab[4]);
        assert_eq!(lab[2], lab[3]);
        assert_ne!(lab[0], lab[2]);
        assert_ne!(lab[5], lab[0]);
        assert_ne!(lab[5], lab[2]);
        let by_dist = cut(x.len(), &m, |_, d| d < 0.5);
        assert_eq!(by_dist.iter().max(), Some(&2));
    }

    #[test]
    #[allow(clippy::approx_constant)] // données de référence de scipy, pas des constantes
    fn upgma_matches_scipy() {
        // scipy.cluster.hierarchy.linkage(x, "average", metric="cosine") + fcluster(maxclust)
        let x: Vec<Vec<f32>> = vec![
            vec![0.095, 0.187, -1.78, -1.21, -0.484, -0.924, -0.858, 1.05],
            vec![-1.08, -1.11, 1.13, -0.128, 0.086, -0.4, -0.379, 0.628],
            vec![-1.28, -0.419, -2.64, -1.24, -1.03, -1.16, -0.752, 0.343],
            vec![-0.384, 1.5, 0.183, -1.61, -0.41, -0.646, -0.053, 1.75],
            vec![-0.532, -0.22, 1.35, -0.049, 0.227, -1.21, 0.047, -0.017],
            vec![-1.69, -0.575, -1.36, -0.602, -2.64, -0.712, -0.879, -0.924],
            vec![-0.277, 0.24, 0.48, -0.477, -0.651, -1.21, -0.09, 2.25],
            vec![-0.749, -0.803, 0.701, 0.284, -0.013, -1.6, -0.036, 0.429],
            vec![-0.645, -0.066, -1.92, -0.889, -2.05, 0.396, -1.27, 0.621],
            vec![-0.773, 0.507, -1.29, -2.11, -0.637, -1.53, 0.159, 2.69],
            vec![-0.991, -0.995, 0.613, 0.653, -0.0, -1.05, 0.392, 1.01],
            vec![-1.96, -0.505, -1.88, -1.92, -1.69, -0.75, -0.684, 0.387],
            vec![0.055, -0.056, -0.345, -2.09, -1.13, -0.774, -1.22, 1.85],
            vec![-1.54, -0.166, -0.017, 0.824, 0.184, -1.85, 0.72, 1.56],
            vec![-1.38, -0.622, -2.0, -1.88, -1.18, -0.561, -1.3, -0.205],
            vec![-0.374, -0.468, 0.48, -0.983, 0.125, -0.984, -0.356, 1.14],
            vec![-0.828, -0.616, 0.265, 0.177, -0.722, -1.41, 0.963, 0.293],
            vec![-1.98, -0.255, -1.06, -2.16, -1.97, -0.614, -2.32, 0.712],
            vec![-0.013, 0.342, -0.726, -0.618, -0.778, -1.08, -0.605, 0.611],
            vec![0.309, -0.925, 0.665, 0.337, -0.159, -1.24, 0.349, 0.514],
            vec![-1.43, -0.444, -1.2, -0.881, -1.61, -0.573, -2.1, 0.841],
            vec![0.581, 0.214, 0.051, -0.422, 0.044, -0.439, -0.213, 2.25],
            vec![-1.24, -0.103, 0.786, 0.881, 1.23, -0.04, -0.716, -0.318],
            vec![-0.854, -1.07, -1.91, -0.786, -2.83, -1.5, -1.11, 0.298],
            vec![-0.146, 0.322, -0.79, -1.8, -0.555, -1.58, -0.926, 1.64],
            vec![-0.529, -0.377, -0.104, -0.038, -0.494, -1.46, 0.088, 0.226],
            vec![-1.13, -0.254, -0.686, -2.12, -1.31, -0.289, -1.28, -0.599],
            vec![-0.275, 0.745, -0.324, -0.842, -0.629, -0.299, 0.047, 0.02],
            vec![-0.907, -1.8, -1.46, 0.039, 0.906, -0.902, -0.733, 0.131],
            vec![-0.666, -0.363, -1.87, -1.32, -1.82, 0.248, -0.936, 0.401],
            vec![-0.624, 0.605, -0.685, -0.234, -1.22, -1.07, 0.056, 0.545],
            vec![0.541, 0.256, 0.212, 0.82, 0.333, -2.5, 0.121, 0.658],
            vec![-1.29, -1.1, -2.06, -1.4, -1.13, -0.034, -1.27, 1.19],
            vec![-0.332, 0.065, -1.36, 0.051, 0.124, -0.442, 0.461, 1.41],
            vec![-0.363, -0.772, 0.368, 0.389, 1.01, -0.597, -0.064, 0.348],
            vec![-1.73, 0.504, -1.6, -1.25, -2.05, -0.901, -1.31, 0.795],
            vec![-0.234, 0.162, -0.407, -0.825, -1.41, -1.13, -0.452, 1.87],
            vec![-0.955, -0.274, 1.4, 0.169, -0.256, -0.816, -0.03, 0.099],
            vec![-1.07, 0.752, -2.06, -1.41, -2.47, -0.044, -2.02, -0.393],
            vec![0.769, -0.245, 0.375, 0.024, -0.299, -0.66, 1.23, 1.22],
        ];
        let k2: Vec<usize> = vec![
            1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1,
            1, 2, 1, 2,
        ];
        let k3: Vec<usize> = vec![
            1, 3, 1, 1, 3, 1, 1, 3, 1, 1, 3, 1, 1, 3, 1, 1, 3, 1, 1, 3, 1, 1, 2, 1, 1, 3, 1, 1, 2, 1, 1, 3, 1, 1, 2, 1,
            1, 3, 1, 3,
        ];
        let k5: Vec<usize> = vec![
            1, 4, 1, 1, 4, 1, 1, 4, 1, 1, 4, 1, 1, 4, 1, 1, 4, 1, 1, 4, 1, 1, 2, 1, 1, 4, 1, 1, 3, 1, 1, 4, 1, 1, 2, 1,
            1, 4, 1, 5,
        ];
        let m = upgma(&x);
        let tops: Vec<f32> = m[m.len() - 5..].iter().map(|t| t.2).collect();
        for (a, b) in tops.iter().zip([0.5309f32, 0.5612, 0.6289, 0.6995, 0.9253]) {
            assert!((a - b).abs() < 2e-3, "{a} vs {b}");
        }
        let same =
            |a: &[usize], b: &[usize]| (0..a.len()).all(|i| (0..a.len()).all(|j| (a[i] == a[j]) == (b[i] == b[j])));
        for (k, want) in [(2usize, &k2), (3, &k3), (5, &k5)] {
            let got = cut(x.len(), &m, |i, _| i < x.len() - k);
            assert!(same(&got, want), "k = {k}");
        }
    }

    #[test]
    fn cosine_basics() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }
}
