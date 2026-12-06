//! API HTTP locale. Inclut un endpoint compatible OpenAI (`POST /v1/audio/transcriptions`),
//! ce qui permet d'utiliser vocscript comme moteur local pour tout outil parlant l'API OpenAI.

use crate::asr::whisper::Engine;
use crate::config::{Config, Dictionary};
use crate::{export, pipeline, store, text};
use anyhow::{Result, bail};
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxPath, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

#[derive(Args, Clone)]
pub struct ServeArgs {
    /// Adresse d'écoute (défaut : server.bind, 127.0.0.1:8177).
    #[arg(long)]
    pub bind: Option<String>,
    #[arg(short, long)]
    pub model: Option<String>,
}

struct AppState {
    cfg: Config,
    /// Modèle demandé en ligne de commande (sinon general.model) et son nom affiché.
    model: Option<String>,
    model_name: String,
    /// Chargé à la première transcription, déchargé après `server.idle_unload_s` d'inactivité.
    engine: Mutex<Option<Engine>>,
    last_used: Mutex<Instant>,
    token: String,
    /// Écoute sur la boucle locale : sans jeton, l'API complète y reste ouverte.
    loopback: bool,
}

/// Un verrou empoisonné (panique pendant une transcription) ne doit pas bloquer l'API pour toujours.
fn relock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl AppState {
    /// Exécute `f` avec le moteur, en le chargeant d'abord s'il a été déchargé.
    fn with_engine<R>(&self, f: impl FnOnce(&Engine) -> Result<R>) -> Result<R> {
        let mut g = relock(&self.engine);
        if g.is_none() {
            let t0 = Instant::now();
            *g = Some(crate::load_engine(&self.cfg, self.model.as_deref())?);
            eprintln!("modèle chargé en {:.1} s", t0.elapsed().as_secs_f32());
        }
        let r = f(g.as_ref().expect("moteur chargé"));
        *relock(&self.last_used) = Instant::now();
        r
    }

    fn engine_loaded(&self) -> bool {
        match self.engine.try_lock() {
            Ok(g) => g.is_some(),
            Err(TryLockError::Poisoned(e)) => e.into_inner().is_some(),
            Err(TryLockError::WouldBlock) => true, // transcription en cours
        }
    }
}

/// Libère le modèle (≈ 0,6 à 3 Go selon le modèle) quand le serveur ne transcrit plus rien.
fn unloader(s: Arc<AppState>, idle: Duration) {
    loop {
        std::thread::sleep(Duration::from_secs(15));
        if relock(&s.last_used).elapsed() < idle {
            continue;
        }
        let mut g = match s.engine.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => continue,
        };
        if g.take().is_some() {
            eprintln!("modèle déchargé ({} s sans transcription)", idle.as_secs());
        }
    }
}

type St = State<Arc<AppState>>;

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": { "message": self.1 } }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

pub fn run(cfg: Config, a: ServeArgs) -> Result<()> {
    let bind = a.bind.clone().unwrap_or_else(|| cfg.server.bind.clone());
    let host = bind.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']'])).unwrap_or(&bind).to_string();
    let loopback = crate::netguard::is_loopback_host(&host);
    let (token_set, wanted) = (!cfg.server.token.is_empty(), "server.token");
    if !loopback && !token_set {
        bail!("écoute sur {bind} refusée sans jeton : définissez {wanted} pour exposer l'API hors de la machine");
    }
    let model_path = crate::asr::models::resolve(a.model.as_deref().unwrap_or(&cfg.general.model))?;
    let idle = cfg.server.idle_unload_s;
    let state = Arc::new(AppState {
        token: cfg.server.token.clone(),
        loopback,
        model: a.model.clone(),
        model_name: crate::asr::models::display_name(&model_path),
        engine: Mutex::new(None),
        last_used: Mutex::new(Instant::now()),
        cfg,
    });
    if idle == 0 {
        state.with_engine(|_| Ok(()))?;
    } else {
        eprintln!("modèle {} : chargé à la demande, déchargé après {idle} s d'inactivité", state.model_name);
        let s = state.clone();
        std::thread::Builder::new()
            .name("dechargement".into())
            .spawn(move || unloader(s, Duration::from_secs(idle)))?;
    }
    let app = Router::new();
    let app = app
        .route("/v1/models", get(models))
        .route("/v1/audio/transcriptions", post(openai_transcriptions))
        .route("/v1/audio/translations", post(openai_translations))
        .route("/v1/transcribe", post(transcribe_path))
        .route("/v1/transcripts", get(list_transcripts))
        .route("/v1/transcripts/{id}", get(get_transcript))
        .route("/v1/dictations", get(list_dictations))
        .route("/v1/clean", post(clean))
        .route("/v1/summarize", post(summarize))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .route("/health", get(health))
        .route("/openapi.json", get(openapi))
        .route("/docs", get(docs))
        .route("/", get(docs))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
        .with_state(state);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        // Adresse Tailscale absente (connexion pas encore établie, VPN coupé) : on attend qu'elle revienne.
        let mut warned = false;
        let listener = loop {
            match tokio::net::TcpListener::bind(&bind).await {
                Ok(l) => break l,
                Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => {
                    if !warned {
                        eprintln!(
                            "{bind} indisponible pour l'instant (Tailscale déconnecté ?) : nouvel essai toutes les 15 s"
                        );
                        warned = true;
                    }
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
                Err(e) => return Err(anyhow::Error::new(e).context(format!("écoute sur {bind}"))),
            }
        };
        eprintln!("API vocscript : http://{bind}  (documentation : http://{bind}/docs)");
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
        Ok::<_, anyhow::Error>(())
    })
}

async fn auth(State(s): St, req: Request, next: Next) -> Response {
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.strip_prefix("Bearer ").unwrap_or(v))
        .unwrap_or("");
    let ok = authorized(&s.token, s.loopback, given);
    if !ok {
        return ApiError(StatusCode::UNAUTHORIZED, "jeton invalide ou absent".into()).into_response();
    }
    next.run(req).await
}

/// `token` ouvre toute l'API ; sans jeton, l'API n'est ouverte que sur la boucle locale.
fn authorized(token: &str, loopback: bool, given: &str) -> bool {
    if !token.is_empty() {
        return ct_eq(given, token);
    }
    loopback
}

/// Comparaison en temps constant (pas de fuite de la longueur du préfixe correct).
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn health(State(s): St) -> Json<Value> {
    Json(json!({ "status": "ok", "model": s.model_name, "loaded": s.engine_loaded(),
                 "local_only": s.cfg.general.local_only, "version": env!("CARGO_PKG_VERSION") }))
}

async fn models(State(s): St) -> Json<Value> {
    let loaded = s.model_name.clone();
    let mut data = vec![
        json!({ "id": "whisper-1", "object": "model", "owned_by": "vocscript", "description": format!("alias de {loaded}") }),
    ];
    for m in crate::asr::models::installed() {
        data.push(json!({ "id": m.name, "object": "model", "owned_by": "vocscript", "loaded": m.name == loaded }));
    }
    Json(json!({ "object": "list", "data": data }))
}

struct Upload {
    path: PathBuf,
    fields: std::collections::HashMap<String, String>,
}

impl Drop for Upload {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn read_upload(mut mp: Multipart) -> Result<Upload, ApiError> {
    let dir = crate::config::base_dir().join("tmp");
    std::fs::create_dir_all(&dir).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut path = None;
    let mut fields = std::collections::HashMap::new();
    while let Some(field) = mp.next_field().await.map_err(|e| bad(e.to_string()))? {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let ext = field
                .file_name()
                .and_then(|f| {
                    f.rsplit('.').next().map(|e| e.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>())
                })
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "bin".into());
            let bytes = field.bytes().await.map_err(|e| bad(e.to_string()))?;
            let p = dir.join(format!(
                "upload-{}-{}.{ext}",
                std::process::id(),
                chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
            ));
            std::fs::write(&p, &bytes).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            path = Some(p);
        } else {
            fields.insert(name, field.text().await.unwrap_or_default());
        }
    }
    Ok(Upload { path: path.ok_or_else(|| bad("champ « file » manquant"))?, fields })
}

async fn run_transcription(
    s: Arc<AppState>,
    path: PathBuf,
    req: pipeline::Request,
) -> Result<crate::asr::Transcript, ApiError> {
    tokio::task::spawn_blocking(move || {
        let dict = Dictionary::load().unwrap_or_default();
        s.with_engine(|eng| pipeline::transcribe_file(eng, &s.cfg, &dict, &path, &req, None))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(ApiError::from)
}

fn openai_request(s: &AppState, f: &std::collections::HashMap<String, String>, translate: bool) -> pipeline::Request {
    let mut req = pipeline::Request::from_config(&s.cfg);
    if let Some(l) = f.get("language").filter(|l| !l.is_empty()) {
        req.language = Config::language_opt(l);
    }
    if let Some(p) = f.get("prompt") {
        req.prompt = p.clone();
    }
    req.translate = translate;
    req.word_timestamps = f.get("timestamp_granularities[]").map(|g| g == "word").unwrap_or(false);
    req
}

async fn openai_common(s: Arc<AppState>, mp: Multipart, translate: bool) -> Result<Response, ApiError> {
    let up = read_upload(mp).await?;
    let req = openai_request(&s, &up.fields, translate);
    let fmt = up.fields.get("response_format").cloned().unwrap_or_else(|| "json".into());
    let t = run_transcription(s, up.path.clone(), req).await?;
    let text = t.segments.iter().map(|x| x.text.trim()).collect::<Vec<_>>().join(" ");
    Ok(match fmt.as_str() {
        "text" => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        "srt" => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], export::to_srt(&t)).into_response(),
        "vtt" => ([(header::CONTENT_TYPE, "text/vtt; charset=utf-8")], export::to_vtt(&t)).into_response(),
        "verbose_json" => Json(json!({
            "task": if translate { "translate" } else { "transcribe" },
            "language": t.language,
            "duration": t.duration_s,
            "text": text,
            "segments": t.segments.iter().enumerate().map(|(i, s)| json!({
                "id": i, "start": s.start, "end": s.end, "text": s.text, "no_speech_prob": s.no_speech_prob
            })).collect::<Vec<_>>(),
            "words": t.segments.iter().flat_map(|s| s.words.iter()).map(|w| json!({"word": w.text, "start": w.start, "end": w.end})).collect::<Vec<_>>(),
        }))
        .into_response(),
        _ => Json(json!({ "text": text })).into_response(),
    })
}

async fn openai_transcriptions(State(s): St, mp: Multipart) -> Result<Response, ApiError> {
    openai_common(s, mp, false).await
}

async fn openai_translations(State(s): St, mp: Multipart) -> Result<Response, ApiError> {
    openai_common(s, mp, true).await
}

#[derive(Deserialize)]
struct PathReq {
    path: String,
    language: Option<String>,
    translate: Option<bool>,
    /// Noms des canaux : ["Moi", "Interlocuteur"]
    channels: Option<Vec<String>>,
    formats: Option<Vec<String>>,
    output_dir: Option<String>,
    save: Option<bool>,
}

async fn transcribe_path(State(s): St, Json(r): Json<PathReq>) -> Result<Json<Value>, ApiError> {
    let path = crate::config::expand_tilde(&r.path);
    if !path.is_file() {
        return Err(bad(format!("fichier introuvable : {}", path.display())));
    }
    let mut req = pipeline::Request::from_config(&s.cfg);
    if let Some(l) = &r.language {
        req.language = Config::language_opt(l);
    }
    req.translate = r.translate.unwrap_or(false);
    req.channel_speakers = r.channels.clone();
    let mut t = run_transcription(s.clone(), path.clone(), req).await?;
    if r.save.unwrap_or(true) && s.cfg.history.enabled {
        t.id = store::Store::open().and_then(|st| st.insert_transcript(&t)).ok();
    }
    let mut written = Vec::new();
    if let Some(f) = &r.formats {
        let formats = export::parse_formats(f).map_err(|e| bad(e.to_string()))?;
        let dir = r
            .output_dir
            .as_deref()
            .map(crate::config::expand_tilde)
            .unwrap_or_else(|| path.parent().unwrap().to_path_buf());
        let stem = path.file_stem().and_then(|x| x.to_str()).unwrap_or("transcription").to_string();
        written = export::write_all(&t, &formats, &dir, &stem, &Default::default())?
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
    }
    Ok(Json(json!({ "transcript": t, "text": t.text(), "files": written })))
}

#[derive(Deserialize)]
struct ListQ {
    q: Option<String>,
    limit: Option<usize>,
}

async fn list_transcripts(Query(q): Query<ListQ>) -> Result<Json<Value>, ApiError> {
    let rows = store::Store::open()?.transcripts(q.q.as_deref(), q.limit.unwrap_or(20))?;
    Ok(Json(json!({ "data": rows })))
}

async fn list_dictations(Query(q): Query<ListQ>) -> Result<Json<Value>, ApiError> {
    let rows = store::Store::open()?.dictations(q.q.as_deref(), q.limit.unwrap_or(20))?;
    Ok(Json(json!({ "data": rows })))
}

#[derive(Deserialize)]
struct FmtQ {
    format: Option<String>,
}

async fn get_transcript(AxPath(id): AxPath<i64>, Query(q): Query<FmtQ>) -> Result<Response, ApiError> {
    let t = store::Store::open()?
        .transcript(id)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("t{id} introuvable")))?;
    match q.format.as_deref() {
        None | Some("json") => Ok(Json(json!(t)).into_response()),
        Some(f) => {
            let f = export::parse_formats(&[f.to_string()]).map_err(|e| bad(e.to_string()))?;
            if f[0] == "docx" {
                return Err(bad("docx non disponible via l'API"));
            }
            let body = export::render(&t, &f[0], &Default::default())?;
            let ct = if f[0] == "html" { "text/html; charset=utf-8" } else { "text/plain; charset=utf-8" };
            Ok(([(header::CONTENT_TYPE, ct)], body).into_response())
        }
    }
}

#[derive(Deserialize)]
struct CleanReq {
    text: String,
    profile: Option<String>,
    app: Option<String>,
}

async fn clean(State(s): St, Json(r): Json<CleanReq>) -> Result<Json<Value>, ApiError> {
    let s2 = s.clone();
    let out = tokio::task::spawn_blocking(move || {
        let dict = Dictionary::load().unwrap_or_default();
        let profile = r.profile.unwrap_or_else(|| s2.cfg.dictation.profile.clone());
        let p = text::process_dictation(
            &s2.cfg,
            &dict,
            &r.text,
            &profile,
            r.app.as_deref().unwrap_or(""),
            &s2.cfg.general.language,
        );
        json!({ "text": p.text, "llm_used": p.llm_used, "llm_error": p.llm_error })
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SumReq {
    id: Option<i64>,
    text: Option<String>,
    kind: Option<String>,
}

async fn summarize(State(s): St, Json(r): Json<SumReq>) -> Result<Json<Value>, ApiError> {
    let txt = match (r.id, r.text) {
        (Some(id), _) => store::Store::open()?
            .transcript(id)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("t{id} introuvable")))?
            .text(),
        (None, Some(t)) => t,
        _ => return Err(bad("« id » ou « text » requis")),
    };
    let kind = r.kind.unwrap_or_else(|| "resume".into());
    let s2 = s.clone();
    let out = tokio::task::spawn_blocking(move || text::llm::summarize(&s2.cfg, &txt, &kind))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(json!({ "summary": out })))
}

async fn openapi() -> Json<Value> {
    Json(openapi_spec())
}

pub fn openapi_spec() -> Value {
    let multipart = json!({
        "required": true,
        "content": { "multipart/form-data": { "schema": { "type": "object", "required": ["file"], "properties": {
            "file": { "type": "string", "format": "binary" },
            "model": { "type": "string", "description": "ignoré (modèle chargé par le serveur)" },
            "language": { "type": "string", "example": "fr" },
            "prompt": { "type": "string" },
            "response_format": { "type": "string", "enum": ["json", "text", "srt", "vtt", "verbose_json"] },
            "timestamp_granularities[]": { "type": "string", "enum": ["segment", "word"] }
        }}}}
    });
    json!({
        "openapi": "3.0.3",
        "info": { "title": "vocscript", "version": env!("CARGO_PKG_VERSION"), "description": "Transcription locale (whisper.cpp). Authentification : Bearer si server.token est défini." },
        "components": { "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer" } } },
        "security": [{ "bearer": [] }],
        "paths": {
            "/health": { "get": { "summary": "État du serveur", "security": [], "responses": { "200": { "description": "OK" } } } },
            "/v1/models": { "get": { "summary": "Modèles installés", "responses": { "200": { "description": "Liste" } } } },
            "/v1/audio/transcriptions": { "post": { "summary": "Compatible OpenAI : transcription d'un fichier envoyé", "requestBody": multipart, "responses": { "200": { "description": "Transcription" } } } },
            "/v1/audio/translations": { "post": { "summary": "Compatible OpenAI : traduction vers l'anglais", "requestBody": multipart, "responses": { "200": { "description": "Traduction" } } } },
            "/v1/transcribe": { "post": { "summary": "Transcrit un fichier local (chemin) avec exports optionnels",
                "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["path"], "properties": {
                    "path": { "type": "string" }, "language": { "type": "string" }, "translate": { "type": "boolean" },
                    "channels": { "type": "array", "items": { "type": "string" }, "description": "noms des intervenants par canal" },
                    "formats": { "type": "array", "items": { "type": "string", "enum": export::FORMATS } },
                    "output_dir": { "type": "string" }, "save": { "type": "boolean" } } } } } },
                "responses": { "200": { "description": "Transcription + fichiers écrits" } } } },
            "/v1/transcripts": { "get": { "summary": "Historique / recherche plein texte", "parameters": [
                { "name": "q", "in": "query", "schema": { "type": "string" } }, { "name": "limit", "in": "query", "schema": { "type": "integer" } }],
                "responses": { "200": { "description": "Liste" } } } },
            "/v1/transcripts/{id}": { "get": { "summary": "Une transcription", "parameters": [
                { "name": "id", "in": "path", "required": true, "schema": { "type": "integer" } },
                { "name": "format", "in": "query", "schema": { "type": "string", "enum": ["json", "txt", "srt", "vtt", "md", "html", "csv"] } }],
                "responses": { "200": { "description": "Transcription" } } } },
            "/v1/dictations": { "get": { "summary": "Historique des dictées", "parameters": [
                { "name": "q", "in": "query", "schema": { "type": "string" } }, { "name": "limit", "in": "query", "schema": { "type": "integer" } }],
                "responses": { "200": { "description": "Liste" } } } },
            "/v1/clean": { "post": { "summary": "Post-traitement de dictée (profil)", "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["text"], "properties": {
                "text": { "type": "string" }, "profile": { "type": "string" }, "app": { "type": "string" } } } } } }, "responses": { "200": { "description": "Texte" } } } },
            "/v1/summarize": { "post": { "summary": "Synthèse LLM d'une transcription", "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "properties": {
                "id": { "type": "integer" }, "text": { "type": "string" }, "kind": { "type": "string", "example": "resume" } } } } } }, "responses": { "200": { "description": "Synthèse" } } } }
        }
    })
}

async fn docs() -> Html<String> {
    let spec = openapi_spec();
    let mut rows = String::new();
    if let Some(paths) = spec["paths"].as_object() {
        for (p, ops) in paths {
            if let Some(ops) = ops.as_object() {
                for (m, op) in ops {
                    rows.push_str(&format!(
                        "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td></tr>",
                        m.to_uppercase(),
                        export::html_escape(p),
                        export::html_escape(op["summary"].as_str().unwrap_or(""))
                    ));
                }
            }
        }
    }
    Html(format!(
        r#"<!doctype html><html lang="fr"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>vocscript API</title>
<style>:root{{--bg:#fff;--fg:#1d1d1f;--line:#e5e5ea}}@media (prefers-color-scheme:dark){{:root{{--bg:#1c1c1e;--fg:#f2f2f7;--line:#38383a}}}}
body{{background:var(--bg);color:var(--fg);font:15px/1.5 -apple-system,system-ui,sans-serif;max-width:900px;margin:0 auto;padding:16px}}table{{border-collapse:collapse;width:100%}}td{{border-bottom:1px solid var(--line);padding:6px 8px;vertical-align:top}}pre{{white-space:pre-wrap;overflow-x:auto}}</style></head>
<body><h1>vocscript — API locale</h1><p>Spécification : <a href="/openapi.json">/openapi.json</a> (importable dans Swagger, Bruno, Postman…).</p>
<table>{rows}</table>
<h2>Exemples</h2><pre>curl -F file=@reunion.m4a -F language=fr -F response_format=srt http://127.0.0.1:8177/v1/audio/transcriptions
curl -H 'Content-Type: application/json' -d '{{"path":"~/reunion.m4a","formats":["md","srt"]}}' http://127.0.0.1:8177/v1/transcribe
curl 'http://127.0.0.1:8177/v1/transcripts?q=kerberoasting'</pre>
<p>Client OpenAI : <code>base_url = "http://127.0.0.1:8177/v1"</code>, modèle <code>whisper-1</code>.</p></body></html>"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_opens_api_and_loopback_without_token() {
        assert!(authorized("main", false, "main"));
        assert!(!authorized("main", false, "x"));
        assert!(!authorized("main", true, ""));
        assert!(authorized("", true, ""));
        assert!(!authorized("", false, ""));
        assert!(!ct_eq("abc", "abd") && !ct_eq("abc", "ab") && ct_eq("abc", "abc"));
    }
}
