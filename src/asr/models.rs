//! Catalogue, résolution et téléchargement (vérifié par SHA-256) des modèles ggml.

use crate::config::models_dir;
use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub struct ModelInfo {
    pub name: &'static str,
    pub file: &'static str,
    pub repo: &'static str,
    pub size_mb: u32,
    pub desc: &'static str,
    /// Empreinte SHA-256 épinglée : un fichier différent (dépôt modifié, téléchargement altéré)
    /// est refusé, sans dépendre d'une lecture en direct de l'empreinte.
    pub sha256: &'static str,
}

const WHISPER_REPO: &str = "ggerganov/whisper.cpp";
const VAD_REPO: &str = "ggml-org/whisper-vad";
pub const VAD_MODEL: &str = "silero-v6.2.0";

macro_rules! m {
    ($n:expr, $f:expr, $mb:expr, $d:expr, $sha:expr) => {
        ModelInfo { name: $n, file: $f, repo: WHISPER_REPO, size_mb: $mb, desc: $d, sha256: $sha }
    };
}

pub const CATALOG: &[ModelInfo] = &[
    m!(
        "tiny",
        "ggml-tiny.bin",
        78,
        "Très rapide, précision faible",
        "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21"
    ),
    m!(
        "tiny-q5_1",
        "ggml-tiny-q5_1.bin",
        32,
        "Très rapide, quantifié",
        "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7"
    ),
    m!(
        "base",
        "ggml-base.bin",
        148,
        "Rapide, précision correcte",
        "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"
    ),
    m!(
        "base-q5_1",
        "ggml-base-q5_1.bin",
        60,
        "Rapide, quantifié — tests",
        "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898"
    ),
    m!(
        "small",
        "ggml-small.bin",
        488,
        "Bon compromis",
        "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"
    ),
    m!(
        "small-q5_1",
        "ggml-small-q5_1.bin",
        190,
        "Bon compromis, quantifié",
        "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb"
    ),
    m!(
        "medium",
        "ggml-medium.bin",
        1530,
        "Précis, plus lent",
        "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208"
    ),
    m!(
        "medium-q5_0",
        "ggml-medium-q5_0.bin",
        539,
        "Précis, quantifié",
        "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f"
    ),
    m!(
        "large-v3",
        "ggml-large-v3.bin",
        3100,
        "Le plus précis (lent), traduction",
        "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2"
    ),
    m!(
        "large-v3-q5_0",
        "ggml-large-v3-q5_0.bin",
        1080,
        "Très précis, quantifié, traduction",
        "d75795ecff3f83b5faa89d1900604ad8c780abd5739fae406de19f23ecd98ad1"
    ),
    m!(
        "large-v3-turbo",
        "ggml-large-v3-turbo.bin",
        1620,
        "Quasi large-v3, ~6x plus rapide",
        "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69"
    ),
    m!(
        "large-v3-turbo-q5_0",
        "ggml-large-v3-turbo-q5_0.bin",
        574,
        "Recommandé : précis et rapide (Metal)",
        "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"
    ),
    m!(
        "large-v3-turbo-q8_0",
        "ggml-large-v3-turbo-q8_0.bin",
        874,
        "Turbo quantifié 8 bits",
        "317eb69c11673c9de1e1f0d459b253999804ec71ac4c23c17ecf5fbe24e259a1"
    ),
    ModelInfo {
        name: VAD_MODEL,
        file: "ggml-silero-v6.2.0.bin",
        repo: VAD_REPO,
        size_mb: 1,
        desc: "Détection d'activité vocale (VAD)",
        sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
    },
];

pub fn find(name: &str) -> Option<&'static ModelInfo> {
    CATALOG.iter().find(|m| m.name == name || m.file == name)
}

/// Résout un nom du catalogue ou un chemin vers un fichier de modèle.
pub fn resolve(name_or_path: &str) -> Result<PathBuf> {
    let p = crate::config::expand_tilde(name_or_path);
    if p.is_file() {
        return Ok(p);
    }
    let dir = models_dir();
    if let Some(m) = find(name_or_path) {
        let f = dir.join(m.file);
        if f.is_file() {
            return Ok(f);
        }
        bail!("modèle « {} » absent. Téléchargez-le : vocscript models download {}", m.name, m.name);
    }
    // modèle personnalisé déposé dans le dossier des modèles
    for cand in
        [dir.join(name_or_path), dir.join(format!("{name_or_path}.bin")), dir.join(format!("ggml-{name_or_path}.bin"))]
    {
        if cand.is_file() {
            return Ok(cand);
        }
    }
    Err(anyhow!("modèle inconnu : « {name_or_path} » (voir `vocscript models list`)"))
}

pub fn vad_model_path() -> Option<PathBuf> {
    let p = models_dir().join(find(VAD_MODEL)?.file);
    p.is_file().then_some(p)
}

pub fn display_name(path: &Path) -> String {
    let f = path.file_name().and_then(|s| s.to_str()).unwrap_or("?");
    CATALOG
        .iter()
        .find(|m| m.file == f)
        .map(|m| m.name.to_string())
        .unwrap_or_else(|| f.trim_start_matches("ggml-").trim_end_matches(".bin").to_string())
}

pub struct Installed {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

pub fn installed() -> Vec<Installed> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(models_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|e| e.to_str()) == Some("bin") {
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                v.push(Installed { name: display_name(&p), path: p, size });
            }
        }
    }
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// Télécharge un modèle du catalogue ou une URL arbitraire. Renvoie le chemin installé.
pub fn download(name_or_url: &str, force: bool) -> Result<PathBuf> {
    let dir = models_dir();
    std::fs::create_dir_all(&dir)?;
    let (url, file, sha) = if name_or_url.starts_with("http://") || name_or_url.starts_with("https://") {
        let file = name_or_url
            .rsplit('/')
            .next()
            .and_then(|f| f.split('?').next())
            .filter(|f| !f.is_empty())
            .ok_or_else(|| anyhow!("URL sans nom de fichier"))?
            .to_string();
        (name_or_url.to_string(), file, None)
    } else {
        let m = find(name_or_url)
            .ok_or_else(|| anyhow!("modèle inconnu : {name_or_url} (voir `vocscript models list`)"))?;
        (
            format!("https://huggingface.co/{}/resolve/main/{}", m.repo, m.file),
            m.file.to_string(),
            Some(m.sha256.to_string()),
        )
    };
    let dest = dir.join(&file);
    if dest.is_file() && !force {
        eprintln!("déjà présent : {}", dest.display());
        return Ok(dest);
    }
    download_to(&url, &dest, sha.as_deref())?;
    Ok(dest)
}

/// Progression d'un téléchargement : octets reçus, total (0 : inconnu).
pub type Progress<'a> = &'a dyn Fn(u64, u64);

/// Télécharge `url` vers `dest` (fichier `.part` puis renommé), en vérifiant l'empreinte SHA-256
/// quand elle est connue.
pub fn download_to(url: &str, dest: &Path, sha: Option<&str>) -> Result<()> {
    let pb = std::cell::RefCell::new(None::<indicatif::ProgressBar>);
    let r = download_with(url, dest, sha, &|got, total| {
        let mut pb = pb.borrow_mut();
        let bar = pb.get_or_insert_with(|| {
            let b = indicatif::ProgressBar::new(total);
            if let Ok(st) =
                indicatif::ProgressStyle::with_template("{bar:40} {bytes}/{total_bytes} {bytes_per_sec} ETA {eta}")
            {
                b.set_style(st);
            }
            b
        });
        bar.set_position(got);
    });
    if let Some(b) = pb.borrow().as_ref() {
        b.finish_and_clear();
    }
    r
}

/// Comme [`download_to`], en signalant la progression à `progress` (fenêtre de l'app).
pub fn download_with(url: &str, dest: &Path, sha: Option<&str>, progress: Progress) -> Result<()> {
    let dir = dest.parent().ok_or_else(|| anyhow!("destination sans dossier"))?;
    std::fs::create_dir_all(dir)?;
    let file = dest.file_name().and_then(|f| f.to_str()).unwrap_or("modele");
    eprintln!("téléchargement : {url}");
    let resp = ureq::get(url).call().with_context(|| format!("GET {url}"))?;
    let total: u64 =
        resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
    let tmp = dir.join(format!("{file}.part"));
    let mut out = std::fs::File::create(&tmp)?;
    let mut reader = resp.into_body().into_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut got_bytes = 0u64;
    progress(0, total);
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        got_bytes += n as u64;
        progress(got_bytes, total);
    }
    out.flush()?;
    let got = format!("{:x}", hasher.finalize());
    match sha {
        Some(exp) if exp != got => {
            let _ = std::fs::remove_file(&tmp);
            bail!("empreinte SHA-256 invalide (attendu {exp}, obtenu {got}) : fichier supprimé");
        }
        Some(_) => eprintln!("SHA-256 vérifié : {got}"),
        None => eprintln!("SHA-256 : {got} (aucune empreinte de référence disponible)"),
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn remove(name: &str) -> Result<PathBuf> {
    let p = resolve(name)?;
    if !p.starts_with(models_dir()) {
        bail!("refus de supprimer un fichier hors du dossier des modèles : {}", p.display());
    }
    std::fs::remove_file(&p)?;
    Ok(p)
}
