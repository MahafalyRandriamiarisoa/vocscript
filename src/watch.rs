//! Dossiers surveillés : transcription automatique des nouveaux fichiers audio/vidéo.

use crate::audio::decode::is_media_file;
use crate::config::{Config, Dictionary, WatchCfg, expand_tilde};
use crate::{export, pipeline, store};
use anyhow::{Result, bail};
use clap::Args;
use notify::{RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Args, Clone)]
pub struct WatchArgs {
    /// Dossier à surveiller (sinon : sections [[watch]] de la configuration).
    pub dir: Option<PathBuf>,
    #[arg(short, long)]
    pub output_dir: Option<PathBuf>,
    #[arg(short, long, value_delimiter = ',')]
    pub formats: Vec<String>,
    /// keep | move | delete (fichier source une fois transcrit).
    #[arg(long, default_value = "keep")]
    pub after: String,
    #[arg(long)]
    pub move_to: Option<PathBuf>,
    #[arg(short, long)]
    pub recursive: bool,
    #[arg(short, long)]
    pub model: Option<String>,
    #[arg(short, long)]
    pub language: Option<String>,
    /// Ignore les fichiers déjà présents au démarrage.
    #[arg(long)]
    pub only_new: bool,
}

struct Target {
    dir: PathBuf,
    out: Option<PathBuf>,
    formats: Vec<String>,
    after: String,
    move_to: Option<PathBuf>,
    recursive: bool,
    language: String,
}

fn targets(cfg: &Config, a: &WatchArgs) -> Result<Vec<Target>> {
    let list: Vec<WatchCfg> = match &a.dir {
        Some(d) => vec![WatchCfg {
            dir: d.to_string_lossy().into_owned(),
            output_dir: a.output_dir.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            formats: a.formats.clone(),
            after: a.after.clone(),
            move_to: a.move_to.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            recursive: a.recursive,
            language: a.language.clone().unwrap_or_default(),
        }],
        None => cfg.watch.clone(),
    };
    if list.is_empty() {
        bail!("aucun dossier à surveiller : passez un dossier en argument ou ajoutez des sections [[watch]]");
    }
    let mut v = Vec::new();
    for w in list {
        let dir = expand_tilde(&w.dir);
        if !dir.is_dir() {
            bail!("dossier introuvable : {}", dir.display());
        }
        let formats = if w.formats.is_empty() {
            export::parse_formats(&cfg.transcribe.formats)?
        } else {
            export::parse_formats(&w.formats)?
        };
        if !matches!(w.after.as_str(), "" | "keep" | "move" | "delete") {
            bail!("after = keep | move | delete");
        }
        let move_to = (!w.move_to.is_empty()).then(|| expand_tilde(&w.move_to));
        if w.after == "move" && move_to.is_none() {
            bail!("after = move nécessite move_to");
        }
        v.push(Target {
            dir: dir.canonicalize()?,
            out: (!w.output_dir.is_empty()).then(|| expand_tilde(&w.output_dir)),
            formats,
            after: if w.after.is_empty() { "keep".into() } else { w.after },
            move_to,
            recursive: w.recursive,
            language: w.language,
        });
    }
    Ok(v)
}

fn target_for<'a>(targets: &'a [Target], p: &Path) -> Option<&'a Target> {
    targets.iter().find(|t| {
        if t.move_to.as_ref().map(|m| p.starts_with(m)).unwrap_or(false) {
            return false;
        }
        if t.recursive { p.starts_with(&t.dir) } else { p.parent() == Some(t.dir.as_path()) }
    })
}

fn out_dir(t: &Target, f: &Path) -> PathBuf {
    t.out.clone().unwrap_or_else(|| f.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")))
}

fn already_done(t: &Target, f: &Path) -> bool {
    let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let d = out_dir(t, f);
    t.formats.iter().all(|fmt| d.join(format!("{stem}.{fmt}")).exists())
}

pub fn run(cfg: &Config, a: WatchArgs) -> Result<()> {
    let targets = targets(cfg, &a)?;
    let dict = Dictionary::load()?;
    let engine = crate::load_engine(cfg, a.model.as_deref())?;
    let store = if cfg.history.enabled { Some(store::Store::open()?) } else { None };

    let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(tx)?;
    for t in &targets {
        watcher.watch(&t.dir, if t.recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive })?;
        eprintln!(
            "surveillance : {} -> {} [{}] (après : {})",
            t.dir.display(),
            t.out.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "même dossier".into()),
            t.formats.join(","),
            t.after
        );
    }

    // fichiers en attente de stabilisation : chemin -> (taille, dernier changement)
    let mut pending: HashMap<PathBuf, (u64, Instant)> = HashMap::new();
    let mut done: HashSet<PathBuf> = HashSet::new();
    if !a.only_new {
        for t in &targets {
            for f in crate::walk(&t.dir) {
                if is_media_file(&f) && target_for(&targets, &f).is_some() && !already_done(t, &f) {
                    pending.insert(f, (u64::MAX, Instant::now()));
                }
            }
        }
    }
    loop {
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(500)) {
            if let Ok(ev) = ev {
                for p in ev.paths {
                    if is_media_file(&p) && p.is_file() && !done.contains(&p) && target_for(&targets, &p).is_some() {
                        pending.entry(p).or_insert((u64::MAX, Instant::now()));
                    }
                }
            }
        }
        // un fichier est traité quand sa taille n'a pas bougé depuis 3 s (copie/enregistrement terminés)
        let mut ready = Vec::new();
        for (p, (size, since)) in pending.iter_mut() {
            let cur = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            if cur != *size {
                *size = cur;
                *since = Instant::now();
            } else if cur > 0 && since.elapsed() > Duration::from_secs(3) {
                ready.push(p.clone());
            }
        }
        pending.retain(|p, _| p.exists() && !ready.contains(p));
        for f in ready {
            let Some(t) = target_for(&targets, &f) else { continue };
            done.insert(f.clone());
            let mut req = pipeline::Request::from_config(cfg);
            if !t.language.is_empty() {
                req.language = Config::language_opt(&t.language);
            }
            eprintln!("→ {}", f.display());
            match pipeline::transcribe_file(&engine, cfg, &dict, &f, &req, None) {
                Ok(mut tr) => {
                    if let Some(st) = &store {
                        tr.id = st.insert_transcript(&tr).ok();
                    }
                    let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("transcription").to_string();
                    match export::write_all(&tr, &t.formats, &out_dir(t, &f), &stem, &Default::default()) {
                        Ok(paths) => {
                            for p in paths {
                                eprintln!("  {}", p.display());
                            }
                        }
                        Err(e) => eprintln!("  export impossible : {e:#}"),
                    }
                    for l in pipeline::send_webhooks(cfg, &tr) {
                        eprintln!("  {l}");
                    }
                    match t.after.as_str() {
                        "delete" => {
                            let _ = std::fs::remove_file(&f);
                        }
                        "move" => {
                            if let Some(m) = &t.move_to {
                                let _ = std::fs::create_dir_all(m);
                                let dest = m.join(f.file_name().unwrap());
                                if std::fs::rename(&f, &dest).is_err() && std::fs::copy(&f, &dest).is_ok() {
                                    let _ = std::fs::remove_file(&f);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Err(e) => eprintln!("  ÉCHEC : {e:#}"),
            }
        }
    }
}
