//! Mises à jour depuis les releases GitHub du projet, seulement à la demande de l'utilisateur
//! (bouton « Rechercher les mises à jour ») : aucune connexion automatique.
//!
//! L'archive est vérifiée (SHA-256 publié avec la release), puis la nouvelle app doit porter la
//! même signature que l'app installée : une archive signée par quelqu'un d'autre est refusée.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// Dépôt GitHub (« compte/projet »), modifiable à la compilation (fork).
pub const REPO: &str = match option_env!("VOCSCRIPT_REPO") {
    Some(r) => r,
    None => "MahafalyRandriamiarisoa/vocscript",
};
pub const ASSET: &str = "vocscript-macos-arm64.zip";

pub struct Latest {
    pub version: String,
    pub zip_url: String,
    pub sha_url: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(600)))
        .user_agent(concat!("vocscript/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub fn latest() -> Result<Latest> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let v: serde_json::Value = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("GitHub injoignable")?
        .body_mut()
        .read_json()?;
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
            let t = agent().get(u).call()?.body_mut().read_to_string()?;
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
    Ok(())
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
}
