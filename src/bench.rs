//! Banc d'essai reproductible (protocole « départager Willow et ses concurrents ») :
//! WER/CER, latence p50/p95, facteur temps réel, termes critiques, sur un corpus de référence.
//! Les sorties d'autres applications (Willow, Handy, Superwhisper...) peuvent être évaluées
//! sur le même corpus avec `--external Willow=dossier`.
//!
//! Corpus : <dossier>/<catégorie>/<nom>.<audio> + <nom>.txt (référence). Fichiers à la racine :
//! catégorie « general ». Termes critiques : <dossier>/termes.txt (un par ligne).

use crate::asr::AsrOptions;
use crate::audio::decode::{decode_file, is_media_file};
use crate::config::{Config, Dictionary};
use crate::text::{dictionary, wer};
use anyhow::{Context, Result, bail};
use clap::Args;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Args, Clone)]
pub struct BenchArgs {
    /// Dossier du corpus.
    pub corpus: PathBuf,
    /// Modèles à comparer (défaut : modèle configuré).
    #[arg(short, long, value_delimiter = ',')]
    pub models: Vec<String>,
    #[arg(short, long)]
    pub language: Option<String>,
    /// Répétitions par fichier et par modèle (ordre mélangé).
    #[arg(long, default_value_t = 3)]
    pub runs: usize,
    /// Termes critiques (défaut : <corpus>/termes.txt).
    #[arg(long)]
    pub terms: Option<PathBuf>,
    /// Sorties d'une autre application : APP=DOSSIER (DOSSIER/<nom>.txt pour chaque extrait).
    #[arg(long, value_name = "APP=DOSSIER")]
    pub external: Vec<String>,
    /// CSV de synthèse (format du protocole) ; un CSV détaillé est écrit à côté.
    #[arg(short, long, default_value = "bench-results.csv")]
    pub output: PathBuf,
    /// Ajoute une variante avec le dictionnaire personnel (prompt + corrections).
    #[arg(long)]
    pub dict: bool,
    /// Décodage : "dictee" (glouton, comme la dictée) ou "fichier" (beam search 5).
    #[arg(long, default_value = "dictee")]
    pub mode: String,
    /// Mode dictée : encodeur complet (30 s) au lieu de l'encodeur réduit (dictation.fast_encoder).
    #[arg(long)]
    pub full_encoder: bool,
}

struct Item {
    name: String,
    corpus: String,
    audio: PathBuf,
    reference: String,
}

fn load_corpus(dir: &Path) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    for f in crate::walk(dir) {
        if !is_media_file(&f) {
            continue;
        }
        let ref_path = f.with_extension("txt");
        if !ref_path.is_file() {
            eprintln!("ignoré (pas de référence {}) : {}", ref_path.display(), f.display());
            continue;
        }
        let corpus = f
            .parent()
            .filter(|p| *p != dir)
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("general")
            .to_string();
        items.push(Item {
            name: f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string(),
            corpus,
            reference: std::fs::read_to_string(&ref_path)?,
            audio: f,
        });
    }
    items.sort_by(|a, b| (a.corpus.as_str(), a.name.as_str()).cmp(&(b.corpus.as_str(), b.name.as_str())));
    Ok(items)
}

#[derive(Default)]
struct Acc {
    word_err: usize,
    word_ref: usize,
    char_err: usize,
    char_ref: usize,
    latencies: Vec<f64>,
    critical: usize,
    rtf: Vec<f64>,
}

impl Acc {
    fn add(&mut self, w: &wer::ErrorRate, c: &wer::ErrorRate, latency: Option<f64>, missing: usize, rtf: Option<f64>) {
        self.word_err += w.substitutions + w.deletions + w.insertions;
        self.word_ref += w.reference_len;
        self.char_err += c.substitutions + c.deletions + c.insertions;
        self.char_ref += c.reference_len;
        if let Some(l) = latency {
            self.latencies.push(l);
        }
        if let Some(r) = rtf {
            self.rtf.push(r);
        }
        self.critical += missing;
    }
}

/// Mélange déterministe (graine fixe : résultats reproductibles).
fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    for i in (1..v.len()).rev() {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let j = (s >> 33) as usize % (i + 1);
        v.swap(i, j);
    }
}

pub fn run(cfg: &Config, a: BenchArgs) -> Result<()> {
    let items = load_corpus(&a.corpus)?;
    if items.is_empty() {
        bail!("corpus vide : aucun couple <audio> + <audio>.txt dans {}", a.corpus.display());
    }
    let terms_path = a.terms.clone().or_else(|| Some(a.corpus.join("termes.txt")).filter(|p| p.is_file()));
    let terms: Vec<String> = match &terms_path {
        Some(p) => std::fs::read_to_string(p)?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect(),
        None => vec![],
    };
    let lang = a.language.clone().unwrap_or_else(|| cfg.general.language.clone());
    eprintln!("corpus : {} extrait(s), {} terme(s) critique(s), langue {lang}", items.len(), terms.len());

    let details_path = a
        .output
        .with_file_name(format!("{}-details.csv", a.output.file_stem().and_then(|s| s.to_str()).unwrap_or("bench")));
    let mut details = std::fs::File::create(&details_path)?;
    writeln!(details, "app;version;mode;run;corpus;fichier;WER_pct;CER_pct;latence_ms;rtf;termes_manques;hypothese")?;

    // (app, version, mode, corpus) -> accumulateur
    let mut table: BTreeMap<(String, String, String, String), Acc> = BTreeMap::new();
    let version = env!("CARGO_PKG_VERSION").to_string();
    let dict = Dictionary::load().unwrap_or_default();
    let models = if a.models.is_empty() { vec![cfg.general.model.clone()] } else { a.models.clone() };

    // Audio décodé une seule fois.
    let mut audio: Vec<Vec<f32>> = Vec::new();
    for it in &items {
        audio.push(decode_file(&it.audio, false).with_context(|| it.audio.display().to_string())?.mono());
    }

    for model in &models {
        let engine = crate::load_engine(cfg, Some(model))?;
        let mut variants = vec![("brut", false)];
        if a.dict {
            variants.push(("dictionnaire", true));
        }
        for (vname, use_dict) in variants {
            let enc =
                if a.mode == "dictee" && cfg.dictation.fast_encoder && !a.full_encoder { "_encrapide" } else { "" };
            let mode_label = format!("{}{enc}_{}", a.mode, vname);
            let opts = AsrOptions {
                language: Config::language_opt(&lang),
                prompt: if use_dict { dictionary::whisper_prompt(&dict, "") } else { String::new() },
                threads: cfg.threads(),
                vad: a.mode == "fichier" && cfg.general.vad,
                beam_size: if a.mode == "fichier" { 5 } else { 0 },
                drop_annotations: true,
                adaptive_audio_ctx: a.mode == "dictee" && cfg.dictation.fast_encoder && !a.full_encoder,
                ..Default::default()
            };
            // préchauffage (compilation des noyaux Metal) hors mesure
            let _ = engine.transcribe(&vec![0.0; 16_000], &opts, Default::default());
            let mut jobs: Vec<(usize, usize)> =
                (0..items.len()).flat_map(|i| (0..a.runs.max(1)).map(move |r| (i, r))).collect();
            shuffle(&mut jobs, 42);
            let pb = indicatif::ProgressBar::new(jobs.len() as u64);
            pb.set_message(format!("{} {mode_label}", engine.model_name));
            pb.set_style(indicatif::ProgressStyle::with_template("{msg} {bar:30} {pos}/{len}").unwrap());
            for (i, r) in jobs {
                let it = &items[i];
                let t0 = Instant::now();
                let out = engine.transcribe(&audio[i], &opts, Default::default())?;
                let mut hyp = out.segments.iter().map(|s| s.text.trim()).collect::<Vec<_>>().join(" ");
                if use_dict {
                    hyp = dictionary::apply(&hyp, &dict, cfg.cleanup.fuzzy_vocabulary, cfg.cleanup.fuzzy_threshold);
                }
                let latency = t0.elapsed().as_secs_f64() * 1000.0;
                let dur = audio[i].len() as f64 / 16_000.0;
                let w = wer::wer(&it.reference, &hyp);
                let c = wer::cer(&it.reference, &hyp);
                let miss = wer::missing_terms(&it.reference, &hyp, &terms);
                writeln!(
                    details,
                    "vocscript:{};{version};{mode_label};{};{};{};{:.2};{:.2};{:.0};{:.3};{};\"{}\"",
                    engine.model_name,
                    r + 1,
                    it.corpus,
                    it.name,
                    w.rate * 100.0,
                    c.rate * 100.0,
                    latency,
                    latency / 1000.0 / dur.max(0.01),
                    miss.join("|"),
                    hyp.replace('"', "\"\"")
                )?;
                table
                    .entry((
                        format!("vocscript:{}", engine.model_name),
                        version.clone(),
                        mode_label.clone(),
                        it.corpus.clone(),
                    ))
                    .or_default()
                    .add(&w, &c, Some(latency), miss.len(), Some(latency / 1000.0 / dur.max(0.01)));
                pb.inc(1);
            }
            pb.finish_and_clear();
        }
    }

    // Sorties d'autres applications (même corpus).
    for ext in &a.external {
        let (app, dir) = ext.split_once('=').with_context(|| format!("--external attend APP=DOSSIER : {ext}"))?;
        let dir = crate::config::expand_tilde(dir);
        for it in &items {
            let candidates =
                [dir.join(&it.corpus).join(format!("{}.txt", it.name)), dir.join(format!("{}.txt", it.name))];
            let Some(p) = candidates.iter().find(|p| p.is_file()) else {
                eprintln!("{app} : pas de sortie pour {}/{}", it.corpus, it.name);
                continue;
            };
            let hyp = std::fs::read_to_string(p)?;
            let w = wer::wer(&it.reference, &hyp);
            let c = wer::cer(&it.reference, &hyp);
            let miss = wer::missing_terms(&it.reference, &hyp, &terms);
            writeln!(
                details,
                "{app};A_VERIFIER;externe;1;{};{};{:.2};{:.2};;;{};\"{}\"",
                it.corpus,
                it.name,
                w.rate * 100.0,
                c.rate * 100.0,
                miss.join("|"),
                hyp.trim().replace('"', "\"\"")
            )?;
            table.entry((app.to_string(), "A_VERIFIER".into(), "externe".into(), it.corpus.clone())).or_default().add(
                &w,
                &c,
                None,
                miss.len(),
                None,
            );
        }
    }

    let mut out = std::fs::File::create(&a.output)?;
    writeln!(
        out,
        "app;version;mode;langue;corpus;WER_pct;CER_pct;latence_p50_ms;latence_p95_ms;erreurs_critiques;insertion_ok_pct;notes"
    )?;
    println!(
        "{:<34} {:<22} {:<12} {:>7} {:>7} {:>8} {:>8} {:>5} {:>6}",
        "app", "mode", "corpus", "WER %", "CER %", "p50 ms", "p95 ms", "crit.", "RTF"
    );
    for ((app, ver, mode, corpus), acc) in &table {
        let mut l = acc.latencies.clone();
        l.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let (p50, p95) = if l.is_empty() {
            (String::new(), String::new())
        } else {
            (format!("{:.0}", wer::percentile(&l, 50.0)), format!("{:.0}", wer::percentile(&l, 95.0)))
        };
        let werp = acc.word_err as f64 / acc.word_ref.max(1) as f64 * 100.0;
        let cerp = acc.char_err as f64 / acc.char_ref.max(1) as f64 * 100.0;
        let rtf = if acc.rtf.is_empty() {
            String::new()
        } else {
            format!("{:.3}", acc.rtf.iter().sum::<f64>() / acc.rtf.len() as f64)
        };
        let notes = if acc.latencies.is_empty() {
            "sortie externe".to_string()
        } else {
            format!("RTF moyen {rtf}; latence = audio prêt -> texte (hors insertion)")
        };
        writeln!(out, "{app};{ver};{mode};{lang};{corpus};{werp:.2};{cerp:.2};{p50};{p95};{};;{notes}", acc.critical)?;
        println!(
            "{:<34} {:<22} {:<12} {:>7.2} {:>7.2} {:>8} {:>8} {:>5} {:>6}",
            crate::truncate(app, 34),
            mode,
            corpus,
            werp,
            cerp,
            p50,
            p95,
            acc.critical,
            rtf
        );
    }
    eprintln!("synthèse : {}\ndétails  : {}", a.output.display(), details_path.display());
    Ok(())
}
