//! Apprentissage des corrections : après une dictée collée dans un champ, si l'utilisateur
//! corrige un mot (« kubernetis » -> « Kubernetes »), le remplacement est ajouté au dictionnaire.
//!
//! Le champ est relu par l'API Accessibilité ([`super::ax`]) pendant une minute ou deux, en
//! mémoire seulement. Une réécriture de phrase n'est pas une correction : seul un passage d'un
//! à trois mots, remplacé par une graphie voisine et entouré de mots restés en place, compte.
//! Un mot courant n'est jamais appris (« manger » -> « mangé » est de la grammaire, pas une
//! erreur de reconnaissance) : il faut que la forme fautive soit rare dans l'historique.

use crate::config::{Config, Dictionary};
use crate::text::topic;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correction {
    pub wrong: String,
    pub right: String,
}

/// Entrée du journal `learned.json` (affiché par le hub).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Learned {
    pub wrong: String,
    pub right: String,
    pub date: String,
    pub app: String,
}

static RE_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+(?:[-'’][\p{L}\p{N}]+)*").unwrap());

fn words(s: &str) -> Vec<(&str, String)> {
    RE_WORD.find_iter(s).map(|m| (m.as_str(), topic::fold(m.as_str()))).collect()
}

fn squash(s: &str) -> String {
    topic::fold(s).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Champ plus long que cela (écran de terminal, long document) : on y cherche d'abord le passage.
const WINDOW_SLACK: usize = 12;

/// Corrections faites dans `field` au texte `inserted`. `None` : le passage inséré n'est pas
/// (ou plus) dans ce champ, on ne peut rien conclure.
pub fn corrections(inserted: &str, field: &str) -> Option<Vec<Correction>> {
    let w = words(inserted);
    let f_all = words(field);
    if w.len() < 4 || w.len() > 1500 || f_all.len() < 3 {
        return None;
    }
    // Ancre : la dernière occurrence dans le champ d'une suite de trois mots de la dictée
    // (la plus récente, si le même texte a été dicté deux fois).
    let mut anchor = None;
    'scan: for j in (0..f_all.len().saturating_sub(2)).rev() {
        for i in 0..w.len() - 2 {
            if (0..3).all(|k| w[i + k].1 == f_all[j + k].1) {
                anchor = Some((i, j));
                break 'scan;
            }
        }
    }
    let (ai, aj) = anchor?;
    let start = aj.saturating_sub(ai + WINDOW_SLACK);
    let end = (aj + (w.len() - ai) + WINDOW_SLACK).min(f_all.len());
    let f = &f_all[start..end];

    // Plus longue sous-suite commune de mots (alignement).
    let (n, m) = (w.len(), f.len());
    let mut dp = vec![0u16; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[at(i, j)] =
                if w[i].1 == f[j].1 { dp[at(i + 1, j + 1)] + 1 } else { dp[at(i + 1, j)].max(dp[at(i, j + 1)]) };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if w[i].1 == f[j].1 {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[at(i + 1, j)] >= dp[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    // Trop peu de mots restés en place : le texte a été réécrit, ou ce n'est pas lui.
    if pairs.len() * 10 < n * 6 {
        return None;
    }
    let mut out = Vec::new();
    let mut push = |ws: &[(&str, String)], fs: &[(&str, String)]| {
        if let Some(c) = candidate(ws, fs) {
            out.push(c);
        }
    };
    for p in pairs.windows(2) {
        let ((i1, j1), (i2, j2)) = (p[0], p[1]);
        push(&w[i1 + 1..i2], &f[j1 + 1..j2]);
    }
    // Premier et dernier mots de la dictée : seulement si le champ commence ou finit là
    // (sinon ce qui précède ou suit est un autre texte).
    if let Some(&(i1, j1)) = pairs.first()
        && start == 0
        && j1 <= 3
    {
        push(&w[..i1], &f[..j1]);
    }
    if let Some(&(i2, j2)) = pairs.last()
        && end == f_all.len()
        && m - (j2 + 1) <= 3
    {
        push(&w[i2 + 1..], &f[j2 + 1..]);
    }
    Some(out)
}

/// Un passage remplacé est-il une correction d'orthographe (et non une reformulation) ?
fn candidate(ws: &[(&str, String)], fs: &[(&str, String)]) -> Option<Correction> {
    if !(1..=3).contains(&ws.len()) || !(1..=3).contains(&fs.len()) {
        return None;
    }
    let join = |x: &[(&str, String)]| x.iter().map(|w| w.0).collect::<Vec<_>>().join(" ");
    let (wrong, right) = (join(ws), join(fs));
    let (a, b) = (squash(&wrong), squash(&right));
    // même suite de lettres : coupure de ligne d'un terminal, espace, tiret, accent ou casse
    if a == b || a.chars().count() < 4 || b.chars().count() < 3 {
        return None;
    }
    if ws.iter().all(|w| topic::is_stopword(&w.1)) || fs.iter().all(|w| topic::is_stopword(&w.1)) {
        return None;
    }
    if b.chars().all(|c| c.is_numeric()) {
        return None;
    }
    let sim = strsim::normalized_damerau_levenshtein(&a, &b);
    let same_initial = a.chars().next() == b.chars().next();
    (sim >= 0.7 || (sim >= 0.5 && same_initial)).then_some(Correction { wrong, right })
}

/// La graphie corrigée ressemble-t-elle à un nom propre, un sigle ou du jargon ?
fn looks_like_name(right: &str) -> bool {
    right.chars().any(|c| c.is_uppercase() || c.is_numeric())
}

/// Garde-fou contre l'apprentissage d'un mot courant : la forme fautive doit être rare dans
/// l'historique (elle vient d'une erreur de reconnaissance, pas du français de tous les jours).
fn rare_enough(c: &Correction) -> bool {
    let Ok(st) = crate::store::Store::open() else { return false };
    let seen = st.dictations(Some(&c.wrong), 20).map(|v| v.len()).unwrap_or(99)
        + st.transcripts(Some(&c.wrong), 20).map(|v| v.len()).unwrap_or(99);
    // la dictée qui vient d'être corrigée compte pour une
    seen <= if looks_like_name(&c.right) { 6 } else { 1 }
}

fn log_path() -> std::path::PathBuf {
    crate::config::base_dir().join("learned.json")
}

pub fn learned() -> Vec<Learned> {
    std::fs::read_to_string(log_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Ajoute la correction au dictionnaire. Renvoie faux si elle est refusée (mot courant, déjà connue).
fn apply(c: &Correction, app: &str) -> bool {
    let Ok(mut dict) = Dictionary::load() else { return false };
    let key = c.wrong.to_lowercase();
    if dict.replacements.contains_key(&key) || !rare_enough(c) {
        return false;
    }
    dict.replacements.insert(key, c.right.clone());
    if looks_like_name(&c.right) && !dict.vocabulary.iter().any(|v| v == &c.right) {
        dict.vocabulary.push(c.right.clone());
    }
    if dict.save().is_err() {
        return false;
    }
    let mut log = learned();
    log.push(Learned {
        wrong: c.wrong.clone(),
        right: c.right.clone(),
        date: crate::store::now(),
        app: app.to_string(),
    });
    if let Ok(s) = serde_json::to_string_pretty(&log) {
        let _ = std::fs::write(log_path(), s);
    }
    true
}

/// Une nouvelle dictée (ou l'arrêt du démon) met fin à la surveillance en cours.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static NOTIFIER: OnceLock<Box<dyn Fn(String) + Send + Sync>> = OnceLock::new();

/// Fonction appelée avec le message à afficher (« Appris : kubernetis → Kubernetes »).
pub fn set_notifier(f: impl Fn(String) + Send + Sync + 'static) {
    let _ = NOTIFIER.set(Box::new(f));
}

pub fn cancel() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}

const POLL: Duration = Duration::from_millis(900);

/// Surveille le champ de l'application `pid` après l'insertion de `inserted`, dans un fil à part.
pub fn watch(cfg: &Config, inserted: &str, pid: i32, app: &str) {
    if !cfg.dictation.learn_corrections || pid <= 0 || words(inserted).len() < 4 {
        return;
    }
    let me = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let (inserted, app) = (inserted.to_string(), app.to_string());
    let seconds = cfg.dictation.learn_seconds.clamp(10, 600);
    let _ = std::thread::Builder::new().name("apprentissage".into()).spawn(move || {
        std::thread::sleep(Duration::from_millis(1500)); // le collage doit être arrivé
        let deadline = Instant::now() + Duration::from_secs(seconds);
        // dernier état resté identique pendant trois lectures : pas une frappe en cours
        let mut settled: Option<Vec<Correction>> = None;
        let mut last: Option<Vec<Correction>> = None;
        let (mut same, mut seen, mut misses, mut asked) = (0, false, 0, false);
        while GENERATION.load(Ordering::SeqCst) == me && Instant::now() < deadline {
            let value = super::ax::focused(pid).and_then(|f| f.value);
            if value.is_none() && !asked {
                // application Electron qui ne publie son contenu qu'à la demande
                asked = true;
                super::ax::request_web_content(pid);
            }
            match value.as_deref().and_then(|v| corrections(&inserted, v)) {
                Some(c) => {
                    seen = true;
                    misses = 0;
                    if last.as_ref() == Some(&c) {
                        same += 1;
                        if same >= 2 {
                            settled = Some(c);
                        }
                    } else {
                        same = 0;
                        last = Some(c);
                    }
                }
                None => {
                    misses += 1;
                    // texte envoyé ou effacé (après avoir été vu), ou champ illisible ici
                    if (seen && misses >= 3) || (!seen && misses >= 8) {
                        break;
                    }
                }
            }
            std::thread::sleep(POLL);
        }
        let done: Vec<String> = settled
            .unwrap_or_default()
            .iter()
            .filter(|c| apply(c, &app))
            .map(|c| format!("{} → {}", c.wrong, c.right))
            .collect();
        if !done.is_empty()
            && let Some(f) = NOTIFIER.get()
        {
            f(format!("Appris : {}", done.join(", ")));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(wrong: &str, right: &str) -> Correction {
        Correction { wrong: wrong.into(), right: right.into() }
    }

    const DICTEE: &str = "Je vais dire kubernetis, est-ce que tu arrives à bien le transcrire dans le hub ?";

    #[test]
    fn unchanged_text_has_no_correction() {
        assert_eq!(corrections(DICTEE, DICTEE), Some(vec![]));
        let field = format!("Message précédent.\n{DICTEE}\n");
        assert_eq!(corrections(DICTEE, &field), Some(vec![]));
    }

    #[test]
    fn fixed_word_is_found() {
        let field = DICTEE.replace("kubernetis", "Kubernetes");
        assert_eq!(corrections(DICTEE, &field), Some(vec![c("kubernetis", "Kubernetes")]));
        // dans un champ qui contient déjà autre chose avant et après
        let field = format!("Salut, une question. {field} Merci d'avance pour la réponse.");
        assert_eq!(corrections(DICTEE, &field), Some(vec![c("kubernetis", "Kubernetes")]));
    }

    #[test]
    fn two_words_merged_into_one() {
        let said = "on lance votre script sur le serveur pour voir les transcripts du jour";
        let field = said.replace("votre script", "vocscript");
        assert_eq!(corrections(said, &field), Some(vec![c("votre script", "vocscript")]));
    }

    #[test]
    fn rewording_is_not_a_correction() {
        // mot remplacé par un autre mot sans rapport
        let field = DICTEE.replace("transcrire", "comprendre");
        assert_eq!(corrections(DICTEE, &field), Some(vec![]));
        // phrase réécrite : on ne conclut rien
        assert_eq!(corrections(DICTEE, "Peux-tu vérifier que le hub transcrit correctement mon prénom ?"), None);
        // texte parti (message envoyé)
        assert_eq!(corrections(DICTEE, ""), None);
    }

    #[test]
    fn typing_after_the_dictation_is_ignored() {
        let field = format!("{DICTEE} Et aussi une autre question qui n'a rien à voir avec la première.");
        assert_eq!(corrections(DICTEE, &field), Some(vec![]));
    }

    #[test]
    fn last_word_fixed_at_end_of_field() {
        let said = "le compte rendu part ensuite chez exégol";
        assert_eq!(
            corrections(said, "le compte rendu part ensuite chez Exegol-CTF"),
            Some(vec![c("exégol", "Exegol-CTF")])
        );
    }

    #[test]
    fn terminal_line_wrap_and_case_are_not_corrections() {
        // un terminal coupe un mot en fin de ligne ; l'utilisateur met une majuscule
        let said = "il faut relancer le service vocscript sur la machine distante maintenant";
        let field = "│ > il faut relancer le service voc\nscript sur la Machine distante maintenant │";
        assert_eq!(corrections(said, field), Some(vec![]));
    }

    #[test]
    fn found_in_a_long_terminal_screen() {
        let mut screen = String::new();
        for i in 0..300 {
            screen.push_str(&format!("ligne {i} du journal avec des mots divers et variés\n"));
        }
        screen.push_str(&DICTEE.replace("kubernetis", "Kubernetes"));
        screen.push_str("\n$ ");
        assert_eq!(corrections(DICTEE, &screen), Some(vec![c("kubernetis", "Kubernetes")]));
    }
}
