//! Skill « vocscript-depot » pour les agents IA (Claude Code, Codex…) : il leur apprend où se
//! trouve le dépôt des transcriptions et comment le lire. Installé seulement à la demande de
//! l'utilisateur (bouton dans Réglages > Enregistrement, ou `vocscript skill install`), dans le
//! dossier de skills de chaque agent présent sur le Mac.

use crate::config::{self, Config};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub const NAME: &str = "vocscript-depot";
const TEMPLATE: &str = include_str!("../assets/skill/SKILL.md");
/// Présent dans chaque fichier installé : seul un skill portant ce marqueur est remplacé ou retiré.
const MARK: &str = "Installé par vocscript";

/// Agents connus : (nom affiché, dossier racine de l'agent, sous-dossier des skills).
const AGENTS: &[(&str, &str, &str)] =
    &[("Claude Code", ".claude", "skills"), ("Codex", ".codex", "skills"), ("Agents (standard)", ".agents", "skills")];

pub struct Target {
    pub agent: &'static str,
    pub dir: PathBuf,
    /// Le dossier racine de l'agent existe (l'agent est installé).
    pub present: bool,
    /// Notre skill y est installé.
    pub installed: bool,
    /// Un skill du même nom, pas installé par vocscript : on n'y touche pas.
    pub foreign: bool,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn ours(dir: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    Some(text.contains(MARK))
}

pub fn targets() -> Vec<Target> {
    let home = home();
    AGENTS
        .iter()
        .map(|(agent, root, sub)| {
            let dir = home.join(root).join(sub).join(NAME);
            let state = ours(&dir);
            Target {
                agent,
                present: home.join(root).is_dir(),
                installed: state == Some(true),
                foreign: state == Some(false) || (state.is_none() && dir.exists()),
                dir,
            }
        })
        .collect()
}

/// Texte du skill, avec le chemin réel du dépôt.
pub fn render(cfg: &Config) -> Result<String> {
    if cfg.recorder.depot.trim().is_empty() {
        bail!("le dépôt des transcriptions est désactivé (Réglages > Enregistrement)");
    }
    let depot = config::expand_tilde(&cfg.recorder.depot);
    Ok(TEMPLATE.replace("__DEPOT__", &depot.to_string_lossy()))
}

/// Installe (ou met à jour) le skill chez chaque agent présent. Rend les dossiers écrits.
pub fn install(cfg: &Config) -> Result<Vec<PathBuf>> {
    let text = render(cfg)?;
    let mut done = Vec::new();
    for t in targets().into_iter().filter(|t| t.present && !t.foreign) {
        std::fs::create_dir_all(&t.dir).with_context(|| format!("{}", t.dir.display()))?;
        let tmp = t.dir.join(".SKILL.md.new");
        std::fs::write(&tmp, &text)?;
        std::fs::rename(&tmp, t.dir.join("SKILL.md"))?;
        done.push(t.dir);
    }
    if done.is_empty() {
        bail!("aucun agent IA trouvé sur ce Mac (dossiers ~/.claude, ~/.codex ou ~/.agents)");
    }
    Ok(done)
}

/// Retire le skill partout où vocscript l'a installé. Rend les dossiers supprimés.
pub fn uninstall() -> Result<Vec<PathBuf>> {
    let mut done = Vec::new();
    for t in targets().into_iter().filter(|t| t.installed) {
        std::fs::remove_file(t.dir.join("SKILL.md"))?;
        let _ = std::fs::remove_dir(&t.dir); // seulement s'il est vide
        done.push(t.dir);
    }
    Ok(done)
}

/// Le skill installé reflète-t-il encore le dépôt configuré (et cette version du texte) ?
pub fn up_to_date(cfg: &Config) -> bool {
    let Ok(text) = render(cfg) else { return false };
    targets()
        .iter()
        .filter(|t| t.installed)
        .all(|t| std::fs::read_to_string(t.dir.join("SKILL.md")).is_ok_and(|s| s == text))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rendu() {
        let mut cfg = crate::config::Config::default();
        cfg.recorder.depot = "/tmp/essai-depot".into();
        let t = super::render(&cfg).unwrap();
        assert!(t.starts_with("---\nname: vocscript-depot\n"));
        assert!(t.contains("/tmp/essai-depot") && !t.contains("__DEPOT__"));
        assert!(t.contains(super::MARK));
        cfg.recorder.depot = String::new();
        assert!(super::render(&cfg).is_err());
    }
}
