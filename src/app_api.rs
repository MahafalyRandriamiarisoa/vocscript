//! API de la fenêtre de l'app (servie par le hub) : réglages et modèles.
//! Les autorisations et actions système passent, elles, par le canal natif de la fenêtre
//! (processus de l'app), pas par HTTP.

use crate::asr::models;
use crate::config::Config;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/api/settings", get(settings_get).post(settings_post))
        .route("/api/models", get(models_get))
        .route("/api/models/download", post(models_download))
        .route("/api/models/delete", post(models_delete))
        .route("/api/update/check", post(update_check))
        .route("/api/update/install", post(update_install))
        .route("/api/skill", get(skill_get).post(skill_post))
}

// --- skill pour les agents IA (à la demande seulement) ------------------------------

fn skill_state() -> Value {
    let cfg = Config::load().unwrap_or_default();
    let agents: Vec<Value> = crate::skill::targets()
        .iter()
        .map(|t| json!({ "agent": t.agent, "present": t.present, "installed": t.installed, "foreign": t.foreign }))
        .collect();
    json!({
        "agents": agents,
        "installed": crate::skill::targets().iter().any(|t| t.installed),
        "up_to_date": crate::skill::up_to_date(&cfg),
        "depot": !cfg.recorder.depot.trim().is_empty(),
    })
}

async fn skill_get() -> Response {
    match tokio::task::spawn_blocking(skill_state).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct SkillReq {
    action: String,
}

async fn skill_post(Json(r): Json<SkillReq>) -> Response {
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        match r.action.as_str() {
            "install" => crate::skill::install(&Config::load().unwrap_or_default()).map(|_| ())?,
            "uninstall" => crate::skill::uninstall().map(|_| ())?,
            _ => anyhow::bail!("action inconnue"),
        }
        Ok(skill_state())
    })
    .await;
    match res {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// --- mises à jour (bouton ; la recherche quotidienne est faite par le démon) ---------------

async fn update_check() -> Response {
    match tokio::task::spawn_blocking(crate::update::latest).await {
        Ok(Ok(l)) => {
            let cur = env!("CARGO_PKG_VERSION");
            Json(json!({
                "current": cur,
                "latest": l.version,
                "newer": crate::update::newer(&l.version, cur),
                // déjà installée par ce processus : elle s'ouvrira à la relance
                "installed": crate::update::installed(),
            }))
            .into_response()
        }
        Ok(Err(e)) => err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn update_install() -> Response {
    let r = tokio::task::spawn_blocking(|| -> anyhow::Result<String> {
        if let Some(v) = crate::update::installed() {
            anyhow::bail!("version {v} déjà installée : elle s'ouvrira à la relance de vocscript");
        }
        let l = crate::update::latest()?;
        if !crate::update::newer(&l.version, env!("CARGO_PKG_VERSION")) {
            anyhow::bail!("déjà à jour");
        }
        crate::update::install(&l)?;
        eprintln!("mise à jour installée : {}", l.version);
        Ok(l.version)
    })
    .await;
    match r {
        Ok(Ok(v)) => Json(json!({ "ok": true, "version": v })).into_response(),
        Ok(Err(e)) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn err(code: StatusCode, msg: impl std::fmt::Display) -> Response {
    (code, Json(json!({ "error": msg.to_string() }))).into_response()
}

async fn settings_get() -> Response {
    match tokio::task::spawn_blocking(|| crate::settings::current(&Config::load().unwrap_or_default())).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct SettingsReq {
    changes: Map<String, Value>,
}

async fn settings_post(Json(r): Json<SettingsReq>) -> Response {
    match tokio::task::spawn_blocking(move || crate::settings::apply(&r.changes)).await {
        Ok(Ok(restart)) => Json(json!({ "ok": true, "restart": restart })).into_response(),
        Ok(Err(e)) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// --- modèles ----------------------------------------------------------------------

#[derive(Clone, Default)]
struct Dl {
    got: u64,
    total: u64,
    done: bool,
    error: Option<String>,
}

static DOWNLOADS: LazyLock<Mutex<HashMap<String, Dl>>> = LazyLock::new(Default::default);

fn downloads() -> std::sync::MutexGuard<'static, HashMap<String, Dl>> {
    DOWNLOADS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Modèles proposés dans la fenêtre (les autres restent accessibles en ligne de commande).
const SHOWN: &[&str] =
    &["large-v3-turbo-q5_0", "large-v3-turbo-q8_0", "large-v3-turbo", "small-q5_1", "base-q5_1", "medium-q5_0"];

async fn models_get() -> Json<Value> {
    let cfg = Config::load().unwrap_or_default();
    let dir = crate::config::models_dir();
    let dls = downloads().clone();
    let dl_json =
        |name: &str| dls.get(name).map(|d| json!({ "got": d.got, "total": d.total, "done": d.done, "error": d.error }));
    // le modèle utilisé figure toujours dans la liste, même s'il n'est pas parmi les proposés
    let mut names: Vec<&str> = SHOWN.to_vec();
    if !names.contains(&cfg.general.model.as_str()) {
        names.insert(0, cfg.general.model.as_str());
    }
    let list: Vec<Value> = names
        .iter()
        .filter_map(|n| models::find(n))
        .map(|m| {
            json!({
                "name": m.name,
                "size_mb": m.size_mb,
                "desc": m.desc,
                "installed": dir.join(m.file).is_file(),
                "download": dl_json(m.name),
            })
        })
        .collect();
    Json(json!({
        "models": list,
        "active": cfg.general.model,
        "recommended": crate::dictate::system::recommended_model(),
        "vad": { "installed": models::vad_model_path().is_some(), "download": dl_json(models::VAD_MODEL) },
        "diarization": {
            "installed": crate::diarize::models_present(),
            "size_mb": 113,
            "download": dl_json("diarisation"),
        },
    }))
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
}

/// Lance un téléchargement en arrière-plan (action explicite de l'utilisateur : c'est l'une des
/// deux seules sorties réseau de vocscript). Le modèle Whisper entraîne la VAD avec lui.
async fn models_download(Json(r): Json<NameReq>) -> Response {
    let name = r.name;
    let known = name == "diarisation" || models::find(&name).is_some();
    if !known {
        return err(StatusCode::BAD_REQUEST, format!("modèle inconnu : {name}"));
    }
    {
        let mut d = downloads();
        if d.get(&name).is_some_and(|x| !x.done && x.error.is_none()) {
            return Json(json!({ "ok": true, "already": true })).into_response();
        }
        d.insert(name.clone(), Dl::default());
    }
    std::thread::spawn(move || {
        let res = if name == "diarisation" {
            download_diarization(&name)
        } else {
            let r = download_one(&name);
            // la VAD (1 Mo) accompagne le premier modèle
            if r.is_ok() && models::vad_model_path().is_none() {
                let _ = download_one(models::VAD_MODEL);
            }
            r
        };
        let mut d = downloads();
        let e = d.entry(name.clone()).or_default();
        e.done = true;
        if let Err(x) = res {
            eprintln!("téléchargement de {name} : {x:#}");
            e.error = Some(format!("{x:#}"));
        } else {
            eprintln!("téléchargement de {name} : terminé");
        }
    });
    Json(json!({ "ok": true })).into_response()
}

fn download_one(name: &str) -> anyhow::Result<()> {
    let m = models::find(name).ok_or_else(|| anyhow::anyhow!("modèle inconnu"))?;
    let dest = crate::config::models_dir().join(m.file);
    if dest.is_file() {
        return Ok(());
    }
    let url = format!("https://huggingface.co/{}/resolve/main/{}", m.repo, m.file);
    let key = name.to_string();
    models::download_with(&url, &dest, Some(m.sha256), &|got, total| {
        let mut d = downloads();
        let e = d.entry(key.clone()).or_default();
        e.got = got;
        e.total = total;
    })
}

fn download_diarization(key: &str) -> anyhow::Result<()> {
    let all: Vec<_> = crate::diarize::MODELS.iter().filter(|m| !crate::diarize::model_path(m).is_file()).collect();
    let total: u64 = all.len() as u64;
    for (i, m) in all.into_iter().enumerate() {
        let dest = crate::diarize::model_path(m);
        let k = key.to_string();
        models::download_with(m.url, &dest, Some(m.sha256), &|got, t| {
            let mut d = downloads();
            let e = d.entry(k.clone()).or_default();
            // progression globale approximative : fichiers finis + part du fichier en cours
            let frac = if t > 0 { got as f64 / t as f64 } else { 0.0 };
            e.total = 1000;
            e.got = (((i as f64 + frac) / total.max(1) as f64) * 1000.0) as u64;
        })?;
    }
    Ok(())
}

async fn models_delete(Json(r): Json<NameReq>) -> Response {
    let cfg = Config::load().unwrap_or_default();
    if r.name == cfg.general.model || r.name == cfg.general.dictation_model {
        return err(StatusCode::BAD_REQUEST, "modèle utilisé : choisissez-en un autre avant de le supprimer");
    }
    if models::find(&r.name).is_none() || r.name == models::VAD_MODEL {
        return err(StatusCode::BAD_REQUEST, "suppression refusée");
    }
    match models::remove(&r.name) {
        Ok(_) => {
            downloads().remove(&r.name);
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}
