//! Réglages modifiables depuis la fenêtre de l'app : liste blanche de clés, valeurs validées,
//! écriture de `config.toml` qui garde les commentaires et les clés inconnues (toml_edit).
//!
//! Une valeur invalide est refusée avant écriture : un réglage ne doit jamais empêcher l'app de
//! redémarrer (raccourci illisible, modèle inconnu…).

use crate::config::{Config, config_path};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Int(i64, i64),
    Float(f64, f64),
    Choice(&'static [&'static str]),
    Text(usize),
    Hotkey,
    Model,
    Language,
    Path,
    Url,
    Formats,
    Profile,
}

/// Clés réglables, type, et `hot` : appliquée sans relance.
const KEYS: &[(&str, Kind, bool)] = &[
    ("general.language", Kind::Language, false),
    ("general.model", Kind::Model, false),
    ("general.use_gpu", Kind::Bool, false),
    ("general.local_only", Kind::Bool, false),
    // relu par le démon avant chaque recherche : s'applique sans relance
    ("general.check_updates", Kind::Bool, true),
    ("general.vad", Kind::Bool, false),
    (
        "dictation.trigger_key",
        Kind::Choice(&["fn", "right_option", "right_command", "right_control", "right_shift", ""]),
        false,
    ),
    ("dictation.double_tap_ms", Kind::Int(150, 1000), false),
    ("dictation.record_hotkey", Kind::Hotkey, false),
    ("dictation.hotkey", Kind::Hotkey, false),
    ("dictation.command_hotkey", Kind::Hotkey, false),
    ("dictation.mode", Kind::Choice(&["auto", "hold", "toggle"]), false),
    ("dictation.insert", Kind::Choice(&["paste", "type", "clipboard"]), false),
    ("dictation.restore_clipboard", Kind::Bool, false),
    ("dictation.sounds", Kind::Bool, false),
    ("dictation.overlay", Kind::Bool, false),
    ("dictation.profile", Kind::Profile, false),
    ("dictation.max_duration_s", Kind::Int(30, 3600), false),
    ("dictation.keep_mic_open", Kind::Bool, false),
    ("dictation.input_device", Kind::Text(120), false),
    ("dictation.smart_spacing_s", Kind::Int(0, 600), false),
    ("dictation.learn_corrections", Kind::Bool, false),
    ("dictation.fast_encoder", Kind::Bool, false),
    ("dictation.tap_hint", Kind::Bool, true),
    ("cleanup.remove_fillers", Kind::Bool, false),
    ("cleanup.voice_commands", Kind::Bool, false),
    ("cleanup.spoken_punctuation", Kind::Bool, false),
    ("recorder.dir", Kind::Path, false),
    ("recorder.depot", Kind::Path, false),
    ("recorder.discreet", Kind::Bool, false),
    ("recorder.hide_from_capture", Kind::Bool, false),
    ("recorder.live", Kind::Bool, false),
    ("recorder.max_minutes", Kind::Int(5, 720), false),
    ("recorder.summary", Kind::Choice(&["resume", "actions", "chapitres", ""]), false),
    ("transcribe.formats", Kind::Formats, false),
    ("transcribe.diarize", Kind::Bool, false),
    ("history.enabled", Kind::Bool, false),
    ("history.retention_days", Kind::Int(0, 36500), false),
    ("history.audio_retention_days", Kind::Int(0, 36500), false),
    ("listen.input_device", Kind::Text(120), false),
    ("listen.gap_minutes", Kind::Float(0.5, 60.0), false),
    ("listen.summary", Kind::Choice(&["resume", ""]), false),
    ("llm.enabled", Kind::Bool, false),
    ("llm.base_url", Kind::Url, false),
    ("llm.model", Kind::Text(200), false),
];

const FORMATS: &[&str] = &["txt", "srt", "vtt", "json", "md", "html", "csv", "docx"];

fn kind(key: &str) -> Option<(Kind, bool)> {
    KEYS.iter().find(|(k, _, _)| *k == key).map(|(_, t, h)| (*t, *h))
}

/// Valeurs actuelles de toutes les clés réglables (défauts compris), à plat : `{"dictation.sounds": true, …}`.
pub fn current(cfg: &Config) -> Result<Value> {
    let full = serde_json::to_value(cfg)?;
    let mut out = Map::new();
    for (key, _, _) in KEYS {
        let (sec, name) = key.split_once('.').unwrap_or((key, ""));
        if let Some(v) = full.get(sec).and_then(|s| s.get(name)) {
            out.insert((*key).to_string(), v.clone());
        }
    }
    let profiles: Vec<&String> = cfg.profiles.keys().collect();
    Ok(json!({ "values": out, "profiles": profiles, "formats": FORMATS }))
}

/// Contrôle une valeur et la convertit en valeur TOML.
fn check(key: &str, k: Kind, v: &Value, cfg: &Config) -> Result<toml_edit::Value> {
    let bad = || anyhow::anyhow!("valeur refusée pour {key}");
    Ok(match k {
        Kind::Bool => v.as_bool().ok_or_else(bad)?.into(),
        Kind::Int(lo, hi) => {
            let n = v.as_i64().ok_or_else(bad)?;
            if n < lo || n > hi {
                bail!("{key} : entre {lo} et {hi}");
            }
            n.into()
        }
        Kind::Float(lo, hi) => {
            let n = v.as_f64().ok_or_else(bad)?;
            if !(lo..=hi).contains(&n) {
                bail!("{key} : entre {lo} et {hi}");
            }
            n.into()
        }
        Kind::Choice(list) => {
            let s = v.as_str().ok_or_else(bad)?;
            if !list.contains(&s) {
                bail!("{key} : choix inconnu « {s} »");
            }
            s.into()
        }
        Kind::Text(max) => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            if s.chars().count() > max || s.chars().any(char::is_control) {
                bail!("{key} : texte trop long ou invalide");
            }
            s.into()
        }
        Kind::Hotkey => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            let norm = s.to_lowercase().replace(' ', "");
            let ok = s.is_empty()
                || norm == "fn+space"
                || norm == "fn+espace"
                || s.parse::<global_hotkey::hotkey::HotKey>().is_ok();
            if !ok {
                bail!("{key} : raccourci illisible « {s} » (ex. alt+space, ctrl+alt+r)");
            }
            s.into()
        }
        Kind::Model => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            if crate::asr::models::find(s).is_none() {
                bail!("{key} : modèle inconnu « {s} »");
            }
            s.into()
        }
        Kind::Language => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            if !(s == "auto" || (s.len() == 2 && s.chars().all(|c| c.is_ascii_lowercase()))) {
                bail!("{key} : code de langue attendu (fr, en, auto…)");
            }
            s.into()
        }
        Kind::Path => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            if s.chars().any(char::is_control) || (!s.is_empty() && !s.starts_with('/') && !s.starts_with('~')) {
                bail!("{key} : chemin absolu attendu");
            }
            s.into()
        }
        Kind::Url => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            if !(s.starts_with("http://") || s.starts_with("https://")) || s.len() > 300 {
                bail!("{key} : adresse http(s) attendue");
            }
            s.into()
        }
        Kind::Formats => {
            let a = v.as_array().ok_or_else(bad)?;
            let mut arr = toml_edit::Array::new();
            for f in a {
                let f = f.as_str().ok_or_else(bad)?;
                if !FORMATS.contains(&f) {
                    bail!("{key} : format inconnu « {f} »");
                }
                arr.push(f);
            }
            if arr.is_empty() {
                bail!("{key} : au moins un format");
            }
            toml_edit::Value::Array(arr)
        }
        Kind::Profile => {
            let s = v.as_str().ok_or_else(bad)?.trim();
            if !cfg.profiles.contains_key(s) {
                bail!("{key} : profil inconnu « {s} »");
            }
            s.into()
        }
    })
}

/// Applique `changes` (`{"dictation.sounds": false, …}`) à `config.toml`. Renvoie `true` si une
/// relance est nécessaire pour qu'ils prennent effet.
pub fn apply(changes: &Map<String, Value>) -> Result<bool> {
    let path = config_path();
    let cfg = Config::load().unwrap_or_default();
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| crate::config::DEFAULT_CONFIG_TOML.to_string());
    let new = apply_to(&text, changes, &cfg)?;
    let restart = changes.keys().any(|k| kind(k).is_some_and(|(_, hot)| !hot));
    write_atomic(&path, &new.0)?;
    Ok(restart && new.1)
}

/// Cœur de [`apply`], sans disque (testé) : renvoie le nouveau texte et « quelque chose a changé ».
fn apply_to(text: &str, changes: &Map<String, Value>, cfg: &Config) -> Result<(String, bool)> {
    let mut doc: toml_edit::DocumentMut =
        text.parse().context("config.toml illisible : corrigez-le à la main d'abord")?;
    let mut changed = false;
    for (key, v) in changes {
        let (k, _) = kind(key).ok_or_else(|| anyhow::anyhow!("réglage non modifiable : {key}"))?;
        let val = check(key, k, v, cfg)?;
        let (sec, name) = key.split_once('.').context("clé")?;
        if !doc.contains_table(sec) {
            doc[sec] = toml_edit::table();
        }
        let table = doc[sec].as_table_mut().with_context(|| format!("[{sec}] n'est pas une table"))?;
        let before = table.get(name).and_then(|i| i.as_value()).map(|v| v.to_string());
        match table.get_mut(name).and_then(|i| i.as_value_mut()) {
            // la valeur change, ses commentaires (avant et après) restent
            Some(slot) => {
                let decor = slot.decor().clone();
                *slot = val;
                *slot.decor_mut() = decor;
            }
            None => {
                table.insert(name, toml_edit::value(val));
            }
        }
        let after = table.get(name).and_then(|i| i.as_value()).map(|v| v.to_string());
        changed |= before != after;
    }
    let out = doc.to_string();
    // le résultat doit rester une configuration valide
    toml::from_str::<Config>(&out).context("la configuration obtenue serait invalide")?;
    Ok((out, changed))
}

fn write_atomic(path: &std::path::Path, text: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().context("dossier de la configuration")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(".config.toml.tmp");
    std::fs::write(&tmp, text)?;
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn keeps_comments_and_unknown_keys() {
        let text = "# en-tête\n[dictation]\nsounds = true   # sons\nautre = 1\n\n[perso_inconnu]\nx = \"y\"\n";
        let cfg = Config::default();
        let (out, changed) = apply_to(text, &ch(&[("dictation.sounds", json!(false))]), &cfg).unwrap();
        assert!(changed);
        assert!(out.contains("# en-tête"));
        assert!(out.contains("sounds = false   # sons"), "{out}");
        assert!(out.contains("autre = 1"));
        assert!(out.contains("[perso_inconnu]"));
    }

    #[test]
    fn adds_missing_section() {
        let cfg = Config::default();
        let (out, _) = apply_to("", &ch(&[("recorder.max_minutes", json!(90))]), &cfg).unwrap();
        let c: Config = toml::from_str(&out).unwrap();
        assert_eq!(c.recorder.max_minutes, 90);
    }

    #[test]
    fn refuses_invalid_values() {
        let cfg = Config::default();
        for (k, v) in [
            ("dictation.hotkey", json!("pas un raccourci !!")),
            ("general.model", json!("inexistant")),
            ("dictation.double_tap_ms", json!(5)),
            ("dictation.mode", json!("autre")),
            ("general.secret", json!(true)),
            ("transcribe.formats", json!(["exe"])),
            ("llm.base_url", json!("file:///etc/passwd")),
        ] {
            assert!(apply_to("", &ch(&[(k, v.clone())]), &cfg).is_err(), "{k} = {v} accepté");
        }
    }

    #[test]
    fn accepts_hotkeys() {
        let cfg = Config::default();
        for s in ["", "fn+space", "alt+space", "ctrl+alt+r"] {
            assert!(apply_to("", &ch(&[("dictation.record_hotkey", json!(s))]), &cfg).is_ok(), "{s}");
        }
    }

    #[test]
    fn every_key_exists_in_config() {
        let v = current(&Config::default()).unwrap();
        let values = v["values"].as_object().unwrap();
        for (k, _, _) in KEYS {
            assert!(values.contains_key(*k), "clé absente de Config : {k}");
        }
    }
}
