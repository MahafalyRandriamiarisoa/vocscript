//! Dépotoir : dossier commun où chaque enregistrement dépose sa transcription complète en .txt,
//! nommée `AAAA-MM-JJ_HHhMM_sujet-principal.txt`, pour que des agents IA y piochent.
//!
//! Le fichier est écrit à part puis renommé d'un coup : un .txt visible est toujours complet.

use crate::asr::Transcript;
use crate::config::Config;
use crate::export::{self, ExportOptions};
use crate::text::topic::{self, Subject};
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use std::path::{Path, PathBuf};

const README: &str = concat!(
    "# Dépotoir vocscript

Chaque enregistrement (Fn+Espace dans le démon, `vocscript record --transcribe`, ",
    "ou l'écoute continue) dépose ici sa transcription complète en texte brut UTF-8.

- Nom : `AAAA-MM-JJ_HHhMM_sujet-principal.txt` (date et heure du début de l'enregistrement).
  L'ordre alphabétique est l'ordre chronologique.
- En-tête : des lignes `Clé : valeur` (Sujet, Date, Durée, Source, Voix, Langue, Mots-clés,
  Modèle, LLM, Audio, Exports, Historique), puis une ligne vide. `Source` n'apparaît que pour
  un enregistrement fait ailleurs que sur ce Mac (ex. `téléphone · <modèle>`) ou capté par
  l'écoute continue (`écoute continue · Microphone MacBook Pro` : conversation saisie sans
  qu'on ait lancé d'enregistrement, ni `Audio` ni `Exports`, l'audio n'est pas gardé).
  `LLM` n'apparaît que si un modèle de
  langage a rédigé le sujet et le compte rendu (ex. `127.0.0.1 · qwen2.5:7b-instruct`).
- `=== Compte rendu ===` : présent seulement si un LLM a rédigé un compte rendu.
- `=== Transcription ===` : une ligne par segment, `[mm:ss] Voix : texte`. La voix vient des
  canaux (micro + audio système : `Moi`, `Interlocuteur`) ou, avec un seul micro, de la
  diarisation (`Voix 1`, `Voix 2`… ; `Moi` si la voix de l'utilisateur a été apprise). Un
  prénom (« Alice ») a été donné par l'utilisateur dans le hub, qui sert aussi à corriger les
  voix ligne par ligne. Une réplique d'un ou deux mots (« oui », « non ») non corrigée peut
  rester collée à la voix voisine ; l'écoute continue n'a pas de voix (pas d'audio gardé).
- Un .txt présent ici est complet : il est écrit sous un nom caché puis renommé.
- L'audio et les autres formats (srt, json, html) restent dans le dossier indiqué par `Exports`.

Retrouver une réunion : `grep -il \"^Mots-clés.*kerberos\" *.txt`, ou `ls | grep 2026-11-08`.
"
);

/// Nom de fichier : `2026-11-08_14h32_audit-active-directory.txt`.
pub fn file_name(started: &DateTime<Local>, subject: &Subject) -> String {
    let mut s = topic::slug(&subject.title, 60);
    if s.is_empty() {
        s = "enregistrement".into();
    }
    format!("{}_{s}.txt", started.format("%Y-%m-%d_%Hh%M"))
}

/// `~/…` plutôt que le chemin absolu du dossier personnel.
pub fn tilde(p: &Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

fn fmt_duration(secs: f64) -> String {
    let t = secs.max(0.0).round() as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    match (h, m) {
        (0, 0) => format!("{s} s"),
        (0, _) => format!("{m} min {s:02} s"),
        _ => format!("{h} h {m:02} min"),
    }
}

/// Contenu du .txt : en-tête `Clé : valeur`, compte rendu éventuel, transcription horodatée.
pub fn render(
    cfg: &Config,
    t: &Transcript,
    subject: &Subject,
    started: &DateTime<Local>,
    audio: Option<&Path>,
    exports: Option<&Path>,
) -> String {
    let mut h: Vec<(&str, String)> = vec![
        ("Sujet", subject.title.clone()),
        ("Date", started.format("%Y-%m-%d %H:%M").to_string()),
        ("Durée", fmt_duration(t.duration_s)),
    ];
    if let Some(s) = &subject.source {
        h.push(("Source", s.clone()));
    }
    let speakers = t.speakers();
    if !speakers.is_empty() {
        h.push(("Voix", speakers.join(", ")));
    }
    if !t.language.is_empty() {
        h.push(("Langue", t.language.clone()));
    }
    if !subject.keywords.is_empty() {
        h.push(("Mots-clés", subject.keywords.join(", ")));
    }
    h.push(("Modèle", t.model.clone()));
    if let Some(l) = &subject.llm {
        h.push(("LLM", l.clone()));
    }
    // Écoute continue : ni audio ni exports (rien n'est gardé hors du dépotoir).
    if let Some(a) = audio {
        h.push(("Audio", a.display().to_string()));
    }
    if let Some(e) = exports {
        h.push(("Exports", e.display().to_string()));
    }
    if let Some(id) = t.id {
        h.push(("Historique", format!("vocscript history show {id}")));
    }
    let width = h.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for (k, v) in &h {
        out.push_str(&format!("{k:<width$} : {}\n", v.replace('\n', " ")));
    }
    if let Some(s) = t.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("\n=== Compte rendu ===\n\n");
        out.push_str(s.trim());
        out.push('\n');
    }
    out.push_str("\n=== Transcription ===\n\n");
    let body =
        export::to_txt(t, &ExportOptions { timestamps_in_txt: true, pause_marker_s: cfg.transcribe.pause_marker_s });
    if body.trim().is_empty() {
        out.push_str("(rien n'a été entendu)\n");
    } else {
        out.push_str(&body);
    }
    out
}

/// Dépose la transcription dans le dépotoir et renvoie le chemin du .txt.
pub fn write(
    cfg: &Config,
    t: &Transcript,
    subject: &Subject,
    started: &DateTime<Local>,
    audio: Option<&Path>,
    exports: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let Some(dir) = cfg.recorder.depot_dir() else { return Ok(None) };
    std::fs::create_dir_all(&dir).with_context(|| format!("dépotoir {}", dir.display()))?;
    // notice tenue à jour (le format évolue : écoute continue, téléphone…)
    let readme = dir.join("LISEZMOI.md");
    if std::fs::read_to_string(&readme).ok().as_deref() != Some(README) {
        let _ = std::fs::write(&readme, README);
    }
    let name = file_name(started, subject);
    let mut path = dir.join(&name);
    let stem = name.trim_end_matches(".txt").to_string();
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}_{n}.txt"));
        n += 1;
    }
    let tmp = dir.join(format!(".{}.tmp", path.file_name().and_then(|f| f.to_str()).unwrap_or("transcript")));
    std::fs::write(&tmp, render(cfg, t, subject, started, audio, exports))
        .with_context(|| format!("écriture de {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("dépotoir : {}", path.display()))?;
    Ok(Some(path))
}

/// Met à jour un .txt déjà déposé après une nouvelle attribution des voix : ligne `Voix` et
/// transcription réécrites, le reste de l'en-tête et le compte rendu gardés, même nom de fichier.
pub fn rewrite(cfg: &Config, path: &Path, t: &Transcript) -> Result<()> {
    let old = std::fs::read_to_string(path).with_context(|| format!("lecture de {}", path.display()))?;
    let (head, rest) = old.split_once("\n\n").unwrap_or((old.as_str(), ""));
    let mut h: Vec<(String, String)> = head
        .lines()
        .filter_map(|l| l.split_once(" : ").map(|(k, v)| (k.trim().to_string(), v.to_string())))
        .filter(|(k, _)| k != "Voix")
        .collect();
    let speakers = t.speakers();
    if !speakers.is_empty() {
        let at = h.iter().position(|(k, _)| k == "Source").or_else(|| h.iter().position(|(k, _)| k == "Durée"));
        h.insert(at.map(|i| i + 1).unwrap_or(h.len()), ("Voix".into(), speakers.join(", ")));
    }
    let width = h.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for (k, v) in &h {
        out.push_str(&format!("{k:<width$} : {v}\n"));
    }
    // compte rendu éventuel gardé tel quel
    let before_tr = rest.split("=== Transcription ===").next().unwrap_or("");
    out.push('\n');
    out.push_str(before_tr.trim_end_matches('\n'));
    if !before_tr.trim().is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("=== Transcription ===\n\n");
    let body =
        export::to_txt(t, &ExportOptions { timestamps_in_txt: true, pause_marker_s: cfg.transcribe.pause_marker_s });
    out.push_str(if body.trim().is_empty() { "(rien n'a été entendu)\n" } else { &body });
    let dir = path.parent().context("dépotoir")?;
    let tmp = dir.join(format!(".{}.tmp", path.file_name().and_then(|f| f.to_str()).unwrap_or("transcript")));
    std::fs::write(&tmp, out).with_context(|| format!("écriture de {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("dépotoir : {}", path.display()))?;
    Ok(())
}

/// Dossier d'un enregistrement fait par vocscript (Mac ou téléphone) : sous-dossier direct du
/// dossier des enregistrements, hors dépotoir. Le seul où réécrire des exports sans risquer de
/// toucher les fichiers d'un dossier quelconque (`~/Downloads`, un corpus de test…).
pub fn recording_dir(cfg: &Config, source: &str) -> Option<PathBuf> {
    let d = Path::new(source).parent()?.canonicalize().ok()?;
    let root = cfg.recorder.dir().canonicalize().ok()?;
    let depot = cfg.recorder.depot_dir().and_then(|p| p.canonicalize().ok());
    (d.parent() == Some(root.as_path()) && Some(&d) != depot.as_ref()).then_some(d)
}

/// Enregistre une nouvelle attribution des voix (diarisation, correction dans le hub) :
/// historique, exports du dossier de l'enregistrement, .txt du dépotoir. Rend les fichiers réécrits.
pub fn save_voices(cfg: &Config, st: &crate::store::Store, t: &Transcript) -> Result<Vec<PathBuf>> {
    st.update_transcript(t)?;
    let mut out = Vec::new();
    if let Some(dir) = recording_dir(cfg, &t.source) {
        out.extend(export::rewrite_existing(t, &dir)?);
    }
    if let Some(id) = t.id
        && let Some(p) = find_by_history(cfg, id)
    {
        rewrite(cfg, &p, t)?;
        out.push(p);
    }
    Ok(out)
}

/// Retrouve le .txt du dépotoir d'une entrée d'historique (ligne `Historique : vocscript history show <id>`).
pub fn find_by_history(cfg: &Config, id: i64) -> Option<PathBuf> {
    let dir = cfg.recorder.depot_dir()?;
    let needle = format!(": vocscript history show {id}\n");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("txt"))
        .filter(|p| {
            // l'en-tête suffit : on ne lit que le début du fichier
            use std::io::Read;
            let mut head = vec![0u8; 4096];
            let n = std::fs::File::open(p).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
            String::from_utf8_lossy(&head[..n]).split("\n\n").next().is_some_and(|h| format!("{h}\n").contains(&needle))
        })
        .collect();
    found.sort();
    found.pop()
}

/// Ce qu'a retiré [`forget`].
#[derive(Debug, Default)]
pub struct Forgotten {
    pub depot: Option<PathBuf>,
    pub dir: Option<PathBuf>,
    pub history: bool,
}

/// Supprime un enregistrement : son .txt du dépotoir, son dossier (audio et exports) et son entrée
/// d'historique. Garde-fous : le .txt doit être dans le dépotoir et le dossier être un sous-dossier
/// direct du dossier des enregistrements (jamais ce dossier lui-même ni le dépotoir).
pub fn forget(cfg: &Config, txt: Option<&Path>, dir: Option<&Path>, history_id: Option<i64>) -> Result<Forgotten> {
    let mut out = Forgotten::default();
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    if let (Some(txt), Some(depot)) = (txt, cfg.recorder.depot_dir())
        && txt.is_file()
    {
        let t = canon(txt);
        if t.parent() == Some(canon(&depot).as_path()) && t.extension().and_then(|e| e.to_str()) == Some("txt") {
            std::fs::remove_file(&t).with_context(|| format!("suppression de {}", t.display()))?;
            out.depot = Some(t);
        }
    }
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        let d = canon(dir);
        let root = canon(&cfg.recorder.dir());
        let depot = cfg.recorder.depot_dir().map(|p| canon(&p));
        // Dossiers créés par vocscript : `2026-11-10_09h1137` (Mac), `2026-11-10_01h1142_tel` (téléphone).
        let dated = d.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            let b = n.as_bytes();
            b.len() >= 11 && b[4] == b'-' && b[7] == b'-' && b[10] == b'_' && b[..4].iter().all(u8::is_ascii_digit)
        });
        if dated && d.parent() == Some(root.as_path()) && Some(&d) != depot.as_ref() {
            std::fs::remove_dir_all(&d).with_context(|| format!("suppression de {}", d.display()))?;
            out.dir = Some(d);
        }
    }
    if let Some(id) = history_id {
        out.history = crate::store::Store::open()?.delete_transcript(id)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::Segment;
    use chrono::TimeZone;

    fn sample() -> Transcript {
        Transcript {
            title: "x".into(),
            language: "fr".into(),
            duration_s: 125.0,
            model: "large-v3-turbo-q5_0".into(),
            segments: vec![
                Segment {
                    start: 3.0,
                    end: 6.0,
                    text: " Bonjour à tous.".into(),
                    speaker: Some("Moi".into()),
                    ..Default::default()
                },
                Segment {
                    start: 65.0,
                    end: 70.0,
                    text: " On commence.".into(),
                    speaker: Some("Interlocuteur".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn name_and_render() {
        let started = Local.with_ymd_and_hms(2026, 11, 8, 14, 32, 5).unwrap();
        let s = Subject {
            title: "Audit Active Directory, Kerberoasting".into(),
            keywords: vec!["Kerberoasting".into()],
            llm: None,
            source: None,
        };
        assert_eq!(file_name(&started, &s), "2026-11-08_14h32_audit-active-directory-kerberoasting.txt");
        let txt =
            render(&Config::default(), &sample(), &s, &started, Some(Path::new("/a/b.wav")), Some(Path::new("/a")));
        assert!(
            txt.starts_with("Sujet     : Audit Active Directory, Kerberoasting\nDate      : 2026-11-08 14:32\n"),
            "{txt}"
        );
        assert!(txt.contains("Durée     : 2 min 05 s\n"), "{txt}");
        assert!(txt.contains("Voix      : Moi, Interlocuteur\n"), "{txt}");
        assert!(
            txt.contains(
                "=== Transcription ===\n\n[00:03] Moi : Bonjour à tous.\n[01:05] Interlocuteur : On commence.\n"
            ),
            "{txt}"
        );
        assert!(!txt.contains("Compte rendu"));
        assert!(txt.contains("Audio     : /a/b.wav\n"), "{txt}");
        // écoute continue : provenance indiquée, pas d'audio ni d'exports
        let s = Subject { source: Some("écoute continue · Microphone MacBook Pro".into()), ..s };
        let txt = render(&Config::default(), &sample(), &s, &started, None, None);
        assert!(txt.contains("Source    : écoute continue · Microphone MacBook Pro\n"), "{txt}");
        assert!(!txt.contains("Audio") && !txt.contains("Exports"), "{txt}");
    }

    #[test]
    fn writes_atomically_without_clobbering() {
        let dir = std::env::temp_dir().join(format!("vocscript-depot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        cfg.recorder.depot = dir.display().to_string();
        let started = Local.with_ymd_and_hms(2026, 11, 8, 9, 5, 0).unwrap();
        let s = Subject { title: "Point hebdo".into(), ..Default::default() };
        let a = write(&cfg, &sample(), &s, &started, Some(Path::new("/a.wav")), Some(Path::new("/"))).unwrap().unwrap();
        let b = write(&cfg, &sample(), &s, &started, Some(Path::new("/a.wav")), Some(Path::new("/"))).unwrap().unwrap();
        assert_eq!(a.file_name().unwrap(), "2026-11-08_09h05_point-hebdo.txt");
        assert_eq!(b.file_name().unwrap(), "2026-11-08_09h05_point-hebdo_2.txt");
        assert!(dir.join("LISEZMOI.md").exists());
        let hidden = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(hidden, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forget_stays_inside_its_folders() {
        let root = std::env::temp_dir().join(format!("vocscript-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        cfg.recorder.dir = root.display().to_string();
        cfg.recorder.depot = root.join("depotoir").display().to_string();
        let mut t = sample();
        t.id = Some(42);
        let started = Local.with_ymd_and_hms(2026, 11, 10, 9, 11, 0).unwrap();
        let rec = root.join("2026-11-10_09h1137");
        std::fs::create_dir_all(&rec).unwrap();
        std::fs::write(rec.join("enregistrement.wav"), b"x").unwrap();
        let s = Subject { title: "Essai".into(), ..Default::default() };
        let txt = write(&cfg, &t, &s, &started, Some(&rec.join("enregistrement.wav")), Some(&rec)).unwrap().unwrap();
        assert_eq!(find_by_history(&cfg, 42).as_deref(), Some(txt.as_path()));
        assert_eq!(find_by_history(&cfg, 4), None);
        // refus : le dossier racine, le dépotoir, un fichier hors du dépotoir
        let outside = root.join("ailleurs.txt");
        std::fs::write(&outside, b"x").unwrap();
        let f = forget(&cfg, Some(&outside), Some(&root), None).unwrap();
        assert!(f.depot.is_none() && f.dir.is_none() && outside.exists() && root.is_dir());
        let f = forget(&cfg, None, Some(&root.join("depotoir")), None).unwrap();
        assert!(f.dir.is_none() && txt.exists());
        std::fs::create_dir_all(root.join("projets")).unwrap();
        assert!(forget(&cfg, None, Some(&root.join("projets")), None).unwrap().dir.is_none());
        // suppression normale
        let f = forget(&cfg, Some(&txt), Some(&rec), None).unwrap();
        assert!(f.depot.is_some() && f.dir.is_some());
        assert!(!txt.exists() && !rec.exists() && root.join("depotoir/LISEZMOI.md").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
