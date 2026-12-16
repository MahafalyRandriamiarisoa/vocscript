//! Mises à jour depuis les releases GitHub du projet.
//!
//! - À la demande : bouton « Rechercher les mises à jour » (À propos, menus).
//! - Automatiquement, une fois par jour, si `[general] check_updates` est vrai (Réglages >
//!   Confidentialité, activé par défaut) : une seule requête GET à l'API GitHub, qui ne reçoit que
//!   la version de l'app (en-tête User-Agent), aucun identifiant ni statistique. Une nouvelle
//!   version est annoncée une fois par une notification ; rien n'est téléchargé ni installé sans
//!   un clic. Cette recherche ne dépend pas du mode local strict (qui vise le LLM, les webhooks et
//!   les URL), sinon elle serait coupée pour tout le monde.
//!
//! L'archive est vérifiée (SHA-256 publié avec la release), puis la nouvelle app doit porter la
//! même signature que l'app installée : une archive signée par quelqu'un d'autre est refusée.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Dépôt GitHub (« compte/projet »), modifiable à la compilation (fork).
pub const REPO: &str = match option_env!("VOCSCRIPT_REPO") {
    Some(r) => r,
    None => "MahafalyRandriamiarisoa/vocscript",
};
pub const ASSET: &str = "vocscript-macos-arm64.zip";

/// Recherche automatique : intervalle entre deux recherches, et nouvel essai après un échec.
pub const DAY_S: u64 = 24 * 3600;
pub const RETRY_S: u64 = 3 * 3600;

pub struct Latest {
    pub version: String,
    pub zip_url: String,
    pub sha_url: Option<String>,
}

fn agent(timeout_s: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(timeout_s)))
        .user_agent(concat!("vocscript/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub fn latest() -> Result<Latest> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let v: serde_json::Value = agent(30)
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("GitHub injoignable")?
        .body_mut()
        .read_json()?;
    parse_latest(&v)
}

/// Dernière release telle que l'API GitHub la décrit (`releases/latest`).
fn parse_latest(v: &serde_json::Value) -> Result<Latest> {
    let tag = v["tag_name"].as_str().context("release sans étiquette")?;
    let assets = v["assets"].as_array().cloned().unwrap_or_default();
    let find = |name: &str| {
        assets
            .iter()
            .find(|a| a["name"].as_str() == Some(name))
            .and_then(|a| a["browser_download_url"].as_str())
            .map(|s| s.to_string())
    };
    Ok(Latest {
        version: tag.trim_start_matches('v').to_string(),
        zip_url: find(ASSET).context("archive absente de la dernière release")?,
        sha_url: find(&format!("{ASSET}.sha256")),
    })
}

/// `a` plus récente que `b` (versions « 1.2.3 »).
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.split(['.', '-']).take(3).map(|x| x.parse().unwrap_or(0)).collect() };
    parse(a) > parse(b)
}

/// App en cours d'exécution (`…/vocscript.app`), si on tourne depuis un bundle.
pub fn running_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(|p| p.to_path_buf())
}

/// Exigence de signature (« designated requirement ») d'une app.
fn requirement(app: &Path) -> Result<String> {
    let o = std::process::Command::new("/usr/bin/codesign").args(["-d", "-r-"]).arg(app).output()?;
    let all = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    all.lines()
        .find_map(|l| l.trim().strip_prefix("designated => ").map(|s| s.to_string()))
        .context("signature illisible")
}

/// Version installée par ce processus : l'app sur le disque est déjà la nouvelle, elle s'ouvrira à
/// la relance (qui peut attendre la fin d'une dictée ou le dépôt d'une conversation écoutée).
static INSTALLED: Mutex<Option<String>> = Mutex::new(None);

pub fn installed() -> Option<String> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Télécharge, vérifie et installe la dernière version à la place de l'app en cours.
/// L'appelant relance ensuite l'app.
pub fn install(l: &Latest) -> Result<()> {
    let app = running_bundle().context("mise à jour possible seulement depuis vocscript.app")?;
    let parent = app.parent().context("dossier de l'app")?;
    let work = parent.join(".vocscript-maj");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let zip = work.join(ASSET);
    let sha = match &l.sha_url {
        Some(u) => {
            let t = agent(60).get(u).call()?.body_mut().read_to_string()?;
            Some(t.split_whitespace().next().unwrap_or("").to_lowercase())
        }
        None => None,
    };
    let Some(sha) = sha.filter(|s| s.len() == 64) else {
        bail!("empreinte SHA-256 absente de la release : mise à jour refusée")
    };
    crate::asr::models::download_with(&l.zip_url, &zip, Some(&sha), &|_, _| {})?;
    let out = work.join("app");
    let st = std::process::Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(&zip).arg(&out).status()?;
    if !st.success() {
        bail!("archive illisible");
    }
    let new_app = out.join("vocscript.app");
    let st = std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&new_app)
        .status()?;
    if !st.success() {
        bail!("signature de la nouvelle version invalide");
    }
    // même identité que l'app installée : garde les autorisations, refuse une app étrangère
    let (cur, new) = (requirement(&app)?, requirement(&new_app)?);
    if cur != new {
        bail!("la nouvelle version n'est pas signée par le même certificat : installez-la à la main");
    }
    let old = work.join("ancienne.app");
    std::fs::rename(&app, &old).context("remplacement de l'app")?;
    if let Err(e) = std::fs::rename(&new_app, &app) {
        let _ = std::fs::rename(&old, &app);
        return Err(e).context("remplacement de l'app");
    }
    let _ = std::fs::remove_dir_all(&work);
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(l.version.clone());
    Ok(())
}

// --- recherche automatique (une fois par jour) ---------------------------------------------

/// Échéance de la prochaine recherche automatique et dernière version annoncée, gardées d'un
/// lancement à l'autre (`update-check.json`) : une relance ne refait pas la recherche.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoState {
    /// Prochaine recherche (secondes Unix).
    pub next_at: u64,
    /// Version déjà annoncée par une notification (une seule fois par version).
    pub notified: String,
}

fn state_path() -> PathBuf {
    crate::config::base_dir().join("update-check.json")
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// État de la recherche automatique. Sans état (premier lancement, état illisible), la première
/// recherche a lieu un jour plus tard : l'app vient d'être installée, c'est la dernière version,
/// et l'utilisateur a le temps de voir le réglage. Cet état est écrit tout de suite.
pub fn auto_state(now: u64) -> AutoState {
    let read = std::fs::read_to_string(state_path()).ok().and_then(|t| serde_json::from_str::<AutoState>(&t).ok());
    read.unwrap_or_else(|| {
        let s = AutoState { next_at: now + DAY_S, notified: String::new() };
        save_auto_state(&s);
        s
    })
}

pub fn save_auto_state(s: &AutoState) {
    if let Ok(t) = serde_json::to_string(s) {
        let _ = std::fs::write(state_path(), t + "\n");
    }
}

/// Délai après le lancement avant une recherche déjà due : le modèle se charge, le réseau revient
/// après une sortie de veille.
pub fn first_delay_s() -> u64 {
    if std::env::var_os("VOCSCRIPT_TEST_UPDATE").is_some() { 5 } else { 120 }
}

/// Première recherche de ce lancement : à l'échéance gardée, jamais avant le délai de démarrage.
pub fn first_check(next_at: u64, now: u64, delay_s: u64) -> u64 {
    next_at.max(now + delay_s)
}

/// Version à annoncer par une notification : plus récente que celle qui tourne et que la
/// dernière annoncée, et pas déjà installée (relance en attente).
pub fn to_notify(latest: &str, current: &str, notified: &str, installed: Option<&str>) -> bool {
    newer(latest, current) && newer(latest, notified) && installed != Some(latest)
}

/// Recherche automatique (fil de fond) : version de la dernière release.
/// Essai caché : VOCSCRIPT_TEST_UPDATE=0.9.9 (ou « erreur ») remplace la réponse de GitHub, sans
/// connexion (démon de test isolé).
pub fn auto_latest() -> Result<String> {
    match std::env::var("VOCSCRIPT_TEST_UPDATE").as_deref() {
        Ok("erreur") => bail!("GitHub injoignable (essai)"),
        Ok(v) if !v.is_empty() => Ok(v.to_string()),
        _ => latest().map(|l| l.version),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_order() {
        assert!(super::newer("0.2.0", "0.1.9"));
        assert!(super::newer("1.0.0", "0.99.0"));
        assert!(!super::newer("0.2.0", "0.2.0"));
        assert!(!super::newer("0.1.0", "0.2.0"));
    }

    #[test]
    fn release_from_github() {
        let v = serde_json::json!({
            "tag_name": "v0.2.3",
            "assets": [
                { "name": "vocscript-macos-arm64.zip", "browser_download_url": "https://github.com/o/p/releases/download/v0.2.3/vocscript-macos-arm64.zip" },
                { "name": "vocscript-macos-arm64.zip.sha256", "browser_download_url": "https://github.com/o/p/releases/download/v0.2.3/vocscript-macos-arm64.zip.sha256" }
            ]
        });
        let l = super::parse_latest(&v).unwrap();
        assert_eq!(l.version, "0.2.3");
        assert!(l.zip_url.ends_with("/vocscript-macos-arm64.zip"));
        assert!(l.sha_url.is_some_and(|u| u.ends_with(".sha256")));
        // release sans archive, ou réponse d'erreur de l'API
        assert!(super::parse_latest(&serde_json::json!({ "tag_name": "v0.2.3", "assets": [] })).is_err());
        assert!(super::parse_latest(&serde_json::json!({ "message": "Not Found" })).is_err());
    }

    #[test]
    fn notified_once_per_version() {
        use super::to_notify;
        assert!(to_notify("0.2.3", "0.2.2", "", None));
        assert!(!to_notify("0.2.3", "0.2.2", "0.2.3", None), "déjà annoncée");
        assert!(to_notify("0.2.4", "0.2.2", "0.2.3", None), "version suivante");
        assert!(!to_notify("0.2.2", "0.2.2", "", None), "à jour");
        assert!(!to_notify("0.2.3", "0.2.2", "", Some("0.2.3")), "installée, relance en attente");
    }

    #[test]
    fn first_check_waits_for_start() {
        use super::{DAY_S, first_check};
        let now = 1_765_400_000;
        assert_eq!(first_check(0, now, 120), now + 120, "due : après le délai de démarrage");
        assert_eq!(first_check(now + DAY_S, now, 120), now + DAY_S, "pas encore due");
    }
}
