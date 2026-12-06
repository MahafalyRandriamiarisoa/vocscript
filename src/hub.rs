//! Hub web local : vue d'ensemble des dictées et des transcripts (réunions, téléphone, écoute
//! continue), statistiques, résumés de l'écoute passive et correction de mots (dictionnaire).
//!
//! Tout reste sur la machine : écoute sur la boucle locale uniquement, en-tête `Host` vérifié
//! (pas de DNS rebinding), écritures refusées depuis une autre origine (pas de CSRF), aucune
//! ressource externe dans la page (CSP stricte).

use crate::config::{Config, Dictionary};
use crate::store::{Store, TranscriptText};
use crate::text::{dictionary, llm, topic};
use anyhow::{Context, Result, bail};
use axum::extract::{Path as AxPath, Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Datelike, Duration as ChDuration, NaiveDate, NaiveDateTime, Timelike};
use clap::Args;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const DEFAULT_BIND: &str = "127.0.0.1:8188";

#[derive(Args, Clone)]
pub struct HubArgs {
    /// Adresse d'écoute, boucle locale uniquement (défaut : 127.0.0.1:8188).
    #[arg(long)]
    pub bind: Option<String>,
    /// N'ouvre pas le navigateur.
    #[arg(long)]
    pub no_open: bool,
    /// Reste lancé indéfiniment (sinon le hub s'arrête après 30 min sans requête).
    #[arg(long)]
    pub keep: bool,
    /// Rédige par le LLM les comptes rendus manquants, puis quitte : « ecoute » (écoute continue
    /// seulement) ou « tout ». Avec un LLM lent, comptez plusieurs minutes par transcript.
    #[arg(long, value_name = "QUOI")]
    pub summarize_missing: Option<String>,
    /// Ouvre directement l'écoute d'un transcript (« t13 ») : lecture synchronisée avec l'audio
    /// et correction des voix.
    #[arg(long, value_name = "ID")]
    pub transcript: Option<String>,
}

/// Hub publié ailleurs que sur ce Mac : jamais dans cette version (`Hub::replica` reste vide).
type Replica = std::convert::Infallible;

struct Hub {
    cfg: Config,
    /// Valeurs acceptées de l'en-tête Host (« 127.0.0.1:8188 », « localhost:8188 »).
    hosts: Vec<String>,
    last: Mutex<Instant>,
    replica: Option<Replica>,
    /// Hub intégré à la fenêtre de l'app : clé aléatoire du lancement, exigée en cookie (`vk`)
    /// sur chaque requête. Un autre programme de la machine ne peut donc pas lire les données.
    key: Option<String>,
}

/// Les lectures tiennent ce verrou ; la réception d'une nouvelle base le prend en écriture,
/// donc sans aucune connexion SQLite ouverte.
static DB_LOCK: RwLock<()> = RwLock::new(());

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Hub {
    /// Valeur de l'en-tête Host acceptée.
    fn accepts_host(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h == host)
    }

    /// Préfixe des ressources de la page (vide : hub servi à la racine).
    fn base(&self) -> String {
        String::new()
    }
}

type St = State<Arc<Hub>>;

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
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

pub fn run(cfg: Config, a: HubArgs) -> Result<()> {
    if let Some(what) = &a.summarize_missing {
        return summarize_missing(&cfg, what);
    }
    let replica: Option<Replica> = None;
    let is_replica = replica.is_some();
    let bind = a.bind.clone().unwrap_or_else(|| DEFAULT_BIND.to_string());
    let (host, port) = bind.rsplit_once(':').context("adresse attendue : hôte:port")?;
    let host = host.trim_matches(['[', ']']);
    if !crate::netguard::is_loopback_host(host) {
        bail!(
            "le hub n'écoute que sur la boucle locale (127.0.0.1) : il donne accès à tous les transcripts sans jeton"
        );
    }
    let _ = LISTEN_GAP_S.set((cfg.listen.gap_minutes * 60.0).round() as i64);
    let url = match &a.transcript {
        Some(id) => {
            let id: i64 = id.trim_start_matches('t').parse().context("--transcript : attendu t<ID> de l'historique")?;
            format!("http://{bind}/#lecture/{id}")
        }
        None => format!("http://{bind}/"),
    };
    let open = |url: &str| {
        if !a.no_open && !is_replica {
            let _ = std::process::Command::new("open").arg(url).spawn();
        }
    };
    let state = Arc::new(Hub {
        cfg,
        hosts: vec![bind.clone(), format!("localhost:{port}"), format!("127.0.0.1:{port}")],
        last: Mutex::new(Instant::now()),
        replica,
        key: None,
    });
    let app = router(state.clone());
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(&bind).await {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                eprintln!("hub déjà lancé : {url}");
                open(&url);
                return Ok(());
            }
            Err(e) => return Err(anyhow::Error::new(e).context(format!("écoute sur {bind}"))),
        };
        eprintln!("hub vocscript : {url}");
        open(&url);
        let keep = a.keep || is_replica;
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let idle = async {
                    loop {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        if !keep && state.last.lock().unwrap_or_else(|e| e.into_inner()).elapsed() > IDLE_EXIT {
                            eprintln!("hub : 30 min sans requête, arrêt");
                            break;
                        }
                    }
                };
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = idle => {} }
            })
            .await?;
        Ok::<_, anyhow::Error>(())
    })
}

/// Routes du hub (navigateur, réplique ou fenêtre de l'app).
fn router(state: Arc<Hub>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/app.js", get(js))
        .route("/app.css", get(css))
        .route("/api/overview", get(overview))
        .route("/api/passive", get(passive))
        .route("/api/transcripts", get(transcripts))
        .route("/api/transcripts/{id}", get(transcript))
        .route("/api/transcripts/{id}/summary", post(summarize))
        .route("/api/transcripts/{id}/reveal", post(reveal))
        .route("/api/transcripts/{id}/media", get(media))
        .route("/api/transcripts/{id}/voices", post(voices))
        .route("/api/dictations", get(dictations))
        .route("/api/words", get(words))
        .route("/api/dictionary", get(dict_get).post(dict_post))
        .route("/api/dictionary/test", post(dict_test))
        .route("/api/meta", get(meta))
        // réglages, modèles et mises à jour : fenêtre de l'app seulement (pas le hub du navigateur)
        .merge(if state.key.is_some() { app_routes() } else { Router::new() })
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Réglages, modèles et mises à jour de la fenêtre de l'app (binaire complet seulement).
#[cfg(feature = "full")]
fn app_routes() -> Router<Arc<Hub>> {
    crate::app_api::routes()
}
#[cfg(not(feature = "full"))]
fn app_routes() -> Router<Arc<Hub>> {
    Router::new()
}

/// Hub intégré à la fenêtre principale de l'app : écoute sur un port libre de la boucle locale,
/// dans un fil à part, jusqu'à la fin du processus. Rend l'URL à charger (avec la clé du
/// lancement, échangée contre un cookie dès la première page).
pub fn spawn_embedded(cfg: Config) -> Result<String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("hub intégré : écoute locale")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let key = random_hex(16)?;
    let _ = LISTEN_GAP_S.set((cfg.listen.gap_minutes * 60.0).round() as i64);
    let state = Arc::new(Hub {
        cfg,
        hosts: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        last: Mutex::new(Instant::now()),
        replica: None,
        key: Some(key.clone()),
    });
    let app = router(state);
    std::thread::Builder::new().name("hub".into()).spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
            Ok(rt) => rt,
            Err(e) => return eprintln!("hub intégré : {e}"),
        };
        rt.block_on(async move {
            match tokio::net::TcpListener::from_std(listener) {
                Ok(l) => {
                    if let Err(e) = axum::serve(l, app).await {
                        eprintln!("hub intégré arrêté : {e}");
                    }
                }
                Err(e) => eprintln!("hub intégré : {e}"),
            }
        });
    })?;
    Ok(format!("http://127.0.0.1:{port}/?k={key}"))
}

/// `n` octets aléatoires du système, en hexadécimal.
pub fn random_hex(n: usize) -> Result<String> {
    use std::io::Read;
    let mut b = vec![0u8; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Silence qui clôt une conversation de l'écoute continue (`listen.gap_minutes`), en secondes.
static LISTEN_GAP_S: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
const IDLE_EXIT: Duration = Duration::from_secs(30 * 60);

fn secure(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; \
             media-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    );
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Garde-fous. Sur la boucle locale (pas de jeton) : seul un navigateur qui a ouvert le hub
/// lui-même peut lire les données ou modifier le dictionnaire.
async fn guard(State(s): St, req: Request, next: Next) -> Response {
    // En-têtes lus dans un bloc : rien d'emprunté à la requête ne survit jusqu'à l'await.
    let (host, origin, site, ctype, cookie, is_get, path, query) = {
        let hdr = |n: header::HeaderName| req.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        (
            hdr(header::HOST),
            hdr(header::ORIGIN),
            // « Sec-Fetch-Site » : un site tiers qui inclut une ressource du hub s'annonce « cross-site ».
            hdr(header::HeaderName::from_static("sec-fetch-site")),
            hdr(header::CONTENT_TYPE),
            hdr(header::COOKIE),
            req.method() == Method::GET,
            req.uri().path().to_string(),
            req.uri().query().unwrap_or("").to_string(),
        )
    };
    let deny = |code: StatusCode, msg: &str| secure(ApiError(code, msg.into()).into_response());
    if !s.accepts_host(&host) {
        return deny(StatusCode::FORBIDDEN, "hôte refusé");
    }
    let same_origin =
        (origin.is_empty() && is_get) || origin == format!("http://{host}") || origin == format!("https://{host}");
    // « same-site » : une autre application publiée sur le même hôte ou un sous-domaine voisin.
    let foreign = matches!(site.as_str(), "cross-site" | "same-site");
    if !is_get {
        if !same_origin || foreign || !ctype.starts_with("application/json") {
            return deny(StatusCode::FORBIDDEN, "origine refusée");
        }
    } else if foreign && path.starts_with("/api/") {
        return deny(StatusCode::FORBIDDEN, "origine refusée");
    }
    if let Some(k) = &s.key {
        let has = cookie.split(';').any(|c| c.trim().strip_prefix("vk=").is_some_and(|v| ct_eq(v, k)));
        let given = query.split('&').any(|q| q.strip_prefix("k=").is_some_and(|v| ct_eq(v, k)));
        if path == "/" && given {
            let mut resp = secure(next.run(req).await);
            if let Ok(v) = HeaderValue::from_str(&format!("vk={k}; Path=/; HttpOnly; SameSite=Strict")) {
                resp.headers_mut().insert(header::SET_COOKIE, v);
            }
            return resp;
        }
        if !has {
            return deny(StatusCode::UNAUTHORIZED, "clé du lancement absente");
        }
    }
    *s.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    secure(next.run(req).await)
}

async fn meta(State(s): St) -> Json<Value> {
    let v = json!({
        "replica": s.replica.is_some(),
        "version": env!("CARGO_PKG_VERSION"),
        "app": s.key.is_some(),
        "llm": llm::long_tasks_available(&s.cfg),
    });
    Json(v)
}

/// Page HTML, avec ses ressources adressées depuis `Hub::base`.
/// Icône de l'app, en image intégrée (la politique de sécurité n'autorise que `data:`).
static ICON_URI: LazyLock<String> =
    LazyLock::new(|| format!("data:image/svg+xml;base64,{}", b64(include_bytes!("../assets/icon/vocscript.svg"))));

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn html(page: &str, s: &Hub) -> Response {
    let base = s.base();
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        page.replace("__BASE__", &base).replace("__ICON__", &ICON_URI),
    )
        .into_response()
}

async fn page(State(s): St) -> Response {
    html(include_str!("hub_ui/index.html"), &s)
}
async fn js() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("hub_ui/app.js"))
}
async fn css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], include_str!("hub_ui/app.css"))
}

/// Exécute une lecture SQLite hors de la boucle asynchrone.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(move || {
        let _g = DB_LOCK.read().unwrap_or_else(|e| e.into_inner());
        f()
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(ApiError::from)
}

// --- texte --------------------------------------------------------------------

static RE_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+(?:-[\p{L}\p{N}]+)*").unwrap());
static RE_SENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^.!?…\n]+[.!?…]*").unwrap());

fn word_count(s: &str) -> usize {
    s.split_whitespace().count()
}

/// Tournures et verbes de la conversation courante, sans sujet (complète les mots vides de `topic`).
const FILLERS: &[&str] = &[
    "est-ce",
    "qu-est-ce",
    "vas-y",
    "etc",
    "soit",
    "vois",
    "voit",
    "pense",
    "penses",
    "crois",
    "croit",
    "trouve",
    "trouves",
    "passe",
    "parle",
    "parles",
    "dis-moi",
    "a-t-il",
    "y-a",
    "ouais",
    "wesh",
    "ah",
    "mets",
    "sais-tu",
    "peut-etre",
    "est-ce-que",
    "c-etait",
    "etait",
    "veux",
    "dois",
    "doit",
    "reste",
    "arrive",
    "essaie",
    "essaye",
];

/// Mot porteur de sens : ni mot vide, ni nombre, au moins 3 lettres.
fn content_key(surface: &str) -> Option<String> {
    let k = topic::fold(surface);
    if k.chars().count() < 3
        || topic::is_stopword(&k)
        || FILLERS.contains(&k.as_str())
        || k.chars().all(|c| c.is_numeric() || c == '-')
    {
        return None;
    }
    Some(k)
}

/// Compteur de mots : clé repliée -> (occurrences, formes rencontrées).
#[derive(Default)]
struct Freq(HashMap<String, (usize, HashMap<String, usize>)>);

impl Freq {
    fn add(&mut self, text: &str) {
        for m in RE_TOKEN.find_iter(text) {
            if let Some(k) = content_key(m.as_str()) {
                let e = self.0.entry(k).or_default();
                e.0 += 1;
                *e.1.entry(m.as_str().to_string()).or_default() += 1;
            }
        }
    }

    /// Les `n` mots les plus fréquents, sous leur forme la plus courante.
    fn top(&self, n: usize) -> Vec<Value> {
        let mut v: Vec<(&String, &(usize, HashMap<String, usize>))> = self.0.iter().collect();
        v.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
        v.into_iter()
            .take(n)
            .map(|(_, (c, forms))| {
                // forme la plus fréquente ; à égalité, la minuscule (« Audit » en début de phrase)
                let w = forms.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map(|(f, _)| f.clone());
                json!({ "w": w.unwrap_or_default(), "n": c })
            })
            .collect()
    }
}

/// Extraits représentatifs d'un texte, sans LLM : les phrases qui portent le plus de mots
/// récurrents, remises dans l'ordre du discours.
fn extract(text: &str, max: usize) -> Vec<String> {
    let mut tf: HashMap<String, usize> = HashMap::new();
    for m in RE_TOKEN.find_iter(text) {
        if let Some(k) = content_key(m.as_str()) {
            *tf.entry(k).or_default() += 1;
        }
    }
    let mut scored: Vec<(usize, f64, String)> = Vec::new();
    for (i, m) in RE_SENT.find_iter(text).enumerate() {
        let s = m.as_str().trim();
        let n = word_count(s);
        if !(6..=45).contains(&n) {
            continue;
        }
        let mut keys: Vec<String> = RE_TOKEN.find_iter(s).filter_map(|m| content_key(m.as_str())).collect();
        keys.sort();
        keys.dedup();
        let score: f64 = keys.iter().map(|k| tf[k]).filter(|c| *c >= 2).map(|c| (c as f64).ln_1p()).sum();
        if score > 0.0 {
            scored.push((i, score / (n as f64).sqrt(), s.to_string()));
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(max);
    scored.sort_by_key(|x| x.0);
    scored.into_iter().map(|x| x.2).collect()
}

// --- provenance et dates --------------------------------------------------------

/// Famille d'une transcription d'après sa source : écoute continue, réunion (Fn+Espace),
/// téléphone, ou fichier transcrit à la main.
fn kind(source: &str) -> &'static str {
    let file = source.rsplit('/').next().unwrap_or(source);
    if source.starts_with("écoute continue") {
        "ecoute"
    } else if file.starts_with("telephone.") || source.contains("_tel/") {
        "telephone"
    } else if file.starts_with("enregistrement.") {
        "reunion"
    } else {
        "fichier"
    }
}

fn parse_dt(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()
}

/// Début d'une transcription : `created_at` est l'instant du dépôt, donc la fin, pour l'écoute
/// continue, les réunions et le téléphone.
fn started(t: &TranscriptText) -> Option<NaiveDateTime> {
    let end = parse_dt(&t.created_at)?;
    Some(match kind(&t.source) {
        "fichier" => end,
        // l'écoute continue dépose après le silence qui clôt la conversation
        "ecoute" => end - ChDuration::seconds(t.duration_s.round() as i64 + LISTEN_GAP_S.get().copied().unwrap_or(0)),
        _ => end - ChDuration::seconds(t.duration_s.round() as i64),
    })
}

#[derive(Deserialize)]
struct RangeQ {
    /// Derniers jours à garder ; 0 ou absent = tout.
    days: Option<i64>,
}

fn cutoff(days: Option<i64>) -> Option<NaiveDateTime> {
    let d = days.filter(|d| *d > 0)?;
    let today = chrono::Local::now().date_naive();
    (today - ChDuration::days(d - 1)).and_hms_opt(0, 0, 0)
}

// --- vue d'ensemble ---------------------------------------------------------------

#[derive(Default, Clone)]
struct Day {
    dict_n: usize,
    dict_words: usize,
    words: usize,
    minutes: BTreeMap<&'static str, f64>,
}

async fn overview(State(s): St, Query(q): Query<RangeQ>) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let st = Store::open()?;
        let from = cutoff(q.days);
        let keep = |d: &NaiveDateTime| from.is_none_or(|f| *d >= f);
        let mut days: BTreeMap<NaiveDate, Day> = BTreeMap::new();
        let mut heat = vec![vec![0usize; 24]; 7];
        let (mut f_dict, mut f_listen, mut f_all) = (Freq::default(), Freq::default(), Freq::default());

        // dictées
        let mut apps: HashMap<String, (usize, usize)> = HashMap::new();
        let (mut dn, mut dwords, mut dms) = (0usize, 0usize, 0i64);
        let mut lat: Vec<f64> = Vec::new();
        for d in st.dictations(None, 1_000_000)? {
            let Some(at) = parse_dt(&d.created_at).filter(&keep) else { continue };
            let w = word_count(&d.final_text);
            dn += 1;
            dwords += w;
            dms += d.duration_ms;
            if d.latency_ms > 0 {
                lat.push(d.latency_ms as f64);
            }
            let day = days.entry(at.date()).or_default();
            day.dict_n += 1;
            day.dict_words += w;
            day.words += w;
            heat[at.weekday().num_days_from_monday() as usize][at.hour() as usize] += w;
            let a = apps.entry(if d.app.is_empty() { "(inconnue)".into() } else { d.app.clone() }).or_default();
            a.0 += 1;
            a.1 += w;
            f_dict.add(&d.final_text);
            f_all.add(&d.final_text);
        }
        lat.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        // transcriptions
        let mut kinds: BTreeMap<&'static str, (usize, f64, usize)> = BTreeMap::new();
        for t in st.transcripts_all()? {
            let Some(at) = started(&t).filter(&keep) else { continue };
            let k = kind(&t.source);
            let w = word_count(&t.text);
            let e = kinds.entry(k).or_default();
            e.0 += 1;
            e.1 += t.duration_s / 60.0;
            e.2 += w;
            let day = days.entry(at.date()).or_default();
            *day.minutes.entry(k).or_default() += t.duration_s / 60.0;
            day.words += w;
            heat[at.weekday().num_days_from_monday() as usize][at.hour() as usize] += w;
            if k == "ecoute" {
                f_listen.add(&t.text);
            }
            f_all.add(&t.text);
        }

        // série continue, du premier jour gardé à aujourd'hui
        let today = chrono::Local::now().date_naive();
        let first = from.map(|f| f.date()).or_else(|| days.keys().next().copied()).unwrap_or(today);
        let mut series = Vec::new();
        let mut d = first;
        while d <= today {
            let x = days.get(&d).cloned().unwrap_or_default();
            series.push(json!({
                "day": d.format("%Y-%m-%d").to_string(), "dict_n": x.dict_n, "dict_words": x.dict_words,
                "words": x.words, "minutes": x.minutes,
            }));
            d += ChDuration::days(1);
        }
        let mut apps: Vec<(String, (usize, usize))> = apps.into_iter().collect();
        apps.sort_by_key(|a| std::cmp::Reverse(a.1.1));
        let dict_minutes = dms as f64 / 60_000.0;
        Ok(Json(json!({
            "totals": {
                "dictations": dn, "dict_words": dwords, "dict_minutes": dict_minutes,
                "wpm": if dict_minutes > 0.0 { dwords as f64 / dict_minutes } else { 0.0 },
                // au clavier : 40 mots/min, moins le temps passé à dicter
                "saved_minutes": (dwords as f64 / 40.0 - dict_minutes).max(0.0),
                "latency_p50_ms": crate::text::wer::percentile(&lat, 50.0),
                "latency_p95_ms": crate::text::wer::percentile(&lat, 95.0),
                "kinds": kinds.iter().map(|(k, (n, m, w))| (k.to_string(), json!({ "n": n, "minutes": m, "words": w }))).collect::<serde_json::Map<_, _>>(),
            },
            "days": series,
            "heat": heat,
            "apps": apps.into_iter().take(12).map(|(a, (n, w))| json!({ "app": a, "n": n, "words": w })).collect::<Vec<_>>(),
            "top_words": { "dictee": f_dict.top(40), "ecoute": f_listen.top(40), "tout": f_all.top(40) },
            "llm": llm::long_tasks_available(&s.cfg),
        })))
    })
    .await
}

// --- écoute passive -------------------------------------------------------------------

fn summary_of(t: &TranscriptText, max: usize) -> Value {
    match &t.summary {
        Some(s) => json!({ "kind": "llm", "text": s }),
        None => json!({ "kind": "extraits", "lines": extract(&t.text, max) }),
    }
}

async fn passive(Query(q): Query<RangeQ>) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let st = Store::open()?;
        let dict = Dictionary::load().unwrap_or_default();
        let from = cutoff(q.days);
        let mut days: BTreeMap<NaiveDate, Vec<(NaiveDateTime, TranscriptText)>> = BTreeMap::new();
        for t in st.transcripts_all()? {
            if kind(&t.source) != "ecoute" {
                continue;
            }
            let Some(at) = started(&t).filter(|d| from.is_none_or(|f| *d >= f)) else { continue };
            days.entry(at.date()).or_default().push((at, t));
        }
        let out: Vec<Value> = days
            .into_iter()
            .rev()
            .map(|(day, mut items)| {
                items.sort_by_key(|x| x.0);
                let all: String = items.iter().map(|x| x.1.text.as_str()).collect::<Vec<_>>().join("\n");
                let minutes: f64 = items.iter().map(|x| x.1.duration_s).sum::<f64>() / 60.0;
                json!({
                    "day": day.format("%Y-%m-%d").to_string(),
                    "n": items.len(), "minutes": minutes, "words": word_count(&all),
                    "keywords": topic::keywords(&all, &dict, 8),
                    "items": items.iter().map(|(at, t)| json!({
                        "id": t.id, "title": t.title,
                        "start": at.format("%H:%M").to_string(),
                        "start_min": at.hour() * 60 + at.minute(),
                        "duration_s": t.duration_s, "words": word_count(&t.text),
                        "summary": summary_of(t, 3),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(Json(json!({ "days": out })))
    })
    .await
}

// --- transcripts et dictées ---------------------------------------------------------------

#[derive(Deserialize)]
struct ListQ {
    q: Option<String>,
    kind: Option<String>,
    limit: Option<usize>,
}

async fn transcripts(Query(q): Query<ListQ>) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let st = Store::open()?;
        let hits: Option<HashMap<i64, String>> = match q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(query) => Some(st.transcripts(Some(query), 2000)?.into_iter().map(|r| (r.id, r.snippet)).collect()),
            None => None,
        };
        let want = q.kind.as_deref().filter(|k| !k.is_empty() && *k != "tout");
        let rows: Vec<Value> = st
            .transcripts_all()?
            .into_iter()
            .filter(|t| want.is_none_or(|k| kind(&t.source) == k))
            .filter(|t| hits.as_ref().is_none_or(|h| h.contains_key(&t.id)))
            .take(q.limit.unwrap_or(500))
            .map(|t| {
                let snippet = match hits.as_ref().and_then(|h| h.get(&t.id)) {
                    Some(s) => s.clone(),
                    None => crate::truncate(&t.text.replace('\n', " "), 160),
                };
                json!({
                    "id": t.id, "title": t.title, "kind": kind(&t.source),
                    "date": started(&t).map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or(t.created_at.clone()),
                    "duration_s": t.duration_s, "words": word_count(&t.text),
                    "has_summary": t.summary.is_some(), "snippet": snippet,
                })
            })
            .collect();
        Ok(Json(json!({ "transcripts": rows })))
    })
    .await
}

async fn transcript(State(s): St, AxPath(id): AxPath<i64>) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let st = Store::open()?;
        let Some(t) = st.transcript(id)? else {
            return Ok(Err(ApiError(StatusCode::NOT_FOUND, format!("t{id} introuvable"))));
        };
        let dict = Dictionary::load().unwrap_or_default();
        let text = t.text();
        let light = TranscriptText {
            id,
            created_at: t.created_at.clone(),
            title: t.title.clone(),
            source: t.source.clone(),
            duration_s: t.duration_s,
            text: text.clone(),
            summary: t.summary.clone().filter(|x| !x.trim().is_empty()),
        };
        Ok(Ok(Json(json!({
            "id": id, "title": t.title, "kind": kind(&t.source), "source": t.source,
            "date": started(&light).map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or(t.created_at.clone()),
            "duration_s": t.duration_s, "model": t.model, "language": t.language,
            "words": word_count(&text), "keywords": topic::keywords(&text, &dict, 8),
            "summary": summary_of(&light, 5),
            // Le .txt n'est cherché qu'au clic sur « Montrer » : lire ~/Documents peut attendre une
            // autorisation macOS, l'affichage du transcript n'a pas à en dépendre.
            "depot": s.replica.is_none() && s.cfg.recorder.depot_dir().is_some(),
            // Audio servi par /media (pas de lecture ici : ~/Documents peut attendre une autorisation).
            "media": s.replica.is_none() && t.source.starts_with('/') && media_type(std::path::Path::new(&t.source)).is_some(),
            "voices": voice_counts(&t),
            // `i` : rang dans l'historique, que la correction des voix renvoie avec `start`.
            "segments": t.segments.iter().enumerate().filter(|(_, g)| !g.text.trim().is_empty()).map(|(i, g)| json!({
                "i": i, "start": g.start, "end": g.end, "speaker": g.speaker, "manual": g.speaker_manual,
                "text": g.text.trim(),
            })).collect::<Vec<_>>(),
        }))))
    })
    .await?
}

/// Compte rendu à la demande par le LLM configuré ; enregistré dans l'historique et le dépotoir.
async fn summarize(State(s): St, AxPath(id): AxPath<i64>) -> Result<Json<Value>, ApiError> {
    if !llm::long_tasks_available(&s.cfg) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("aucun LLM activé : {} dans la configuration", llm::HOW_TO_ENABLE),
        ));
    }
    blocking(move || {
        let st = Store::open()?;
        let Some(mut t) = st.transcript(id)? else {
            return Ok(Err(ApiError(StatusCode::NOT_FOUND, format!("t{id} introuvable"))));
        };
        let out = llm::summarize(&s.cfg, &t.text(), "resume")?;
        t.summary = Some(out.trim().to_string());
        st.update_transcript(&t)?;
        if let Some(p) = crate::depot::find_by_history(&s.cfg, id) {
            add_summary_to_depot(&p, out.trim())?;
        }
        Ok(Ok(Json(json!({ "summary": { "kind": "llm", "text": out.trim() } }))))
    })
    .await?
}

/// Insère (ou remplace) la section « Compte rendu » d'un .txt du dépotoir, sans toucher au reste.
fn add_summary_to_depot(path: &std::path::Path, summary: &str) -> Result<()> {
    const TR: &str = "=== Transcription ===";
    const CR: &str = "=== Compte rendu ===";
    let old = std::fs::read_to_string(path)?;
    let Some(tr) = old.find(TR) else { return Ok(()) };
    let head_end = old[..tr].find(CR).unwrap_or(tr);
    let new =
        format!("{}\n{CR}\n\n{summary}\n\n{}", old[..head_end].trim_end_matches('\n').to_string() + "\n", &old[tr..]);
    let tmp = path.with_file_name(format!(".{}.tmp", path.file_name().and_then(|f| f.to_str()).unwrap_or("t")));
    std::fs::write(&tmp, new)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Voix d'un transcript dans l'ordre d'apparition, avec leur nombre de lignes.
fn voice_counts(t: &crate::asr::Transcript) -> Vec<Value> {
    let mut v: Vec<(String, usize)> = Vec::new();
    for g in t.segments.iter().filter(|g| !g.text.trim().is_empty()) {
        if let Some(sp) = &g.speaker {
            match v.iter_mut().find(|(n, _)| n == sp) {
                Some(x) => x.1 += 1,
                None => v.push((sp.clone(), 1)),
            }
        }
    }
    v.into_iter().map(|(name, lines)| json!({ "name": name, "lines": lines })).collect()
}

/// Type MIME d'un audio conservé, d'après son extension ; None : pas un média lisible.
fn media_type(p: &std::path::Path) -> Option<&'static str> {
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "audio/webm",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "caf" => "audio/x-caf",
        _ => return None,
    })
}

/// Plus grande tranche envoyée par réponse : le lecteur redemande la suite.
const MEDIA_CHUNK: u64 = 4 << 20;

/// Plage d'octets demandée par le lecteur (« bytes=a-b », « bytes=a- », « bytes=-n »), bornes
/// incluses ; None si elle est illisible ou hors du fichier.
fn parse_range(h: &str, len: u64) -> Option<(u64, u64)> {
    let r = h.trim().strip_prefix("bytes=")?;
    let (a, b) = r.split_once('-')?;
    let last = len.checked_sub(1)?;
    let (a, b) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
            (len.saturating_sub(n), last)
        }
        (a, "") => (a.parse().ok()?, last),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.min(last)),
    };
    (a <= b).then_some((a, b))
}

/// Audio d'un transcript pour la lecture dans le hub, par plages (Safari l'exige pour lire et
/// se déplacer). Seul le fichier enregistré dans l'historique est servi ; jamais en réplique.
async fn media(State(s): St, AxPath(id): AxPath<i64>, headers: axum::http::HeaderMap) -> Result<Response, ApiError> {
    if s.replica.is_some() {
        return Err(ApiError(StatusCode::NOT_FOUND, "pas d'audio sur la réplique".into()));
    }
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::to_string);
    blocking(move || {
        use std::io::{Read, Seek, SeekFrom};
        let Some(t) = Store::open()?.transcript(id)? else {
            return Ok(Err(ApiError(StatusCode::NOT_FOUND, format!("t{id} introuvable"))));
        };
        let p = PathBuf::from(&t.source);
        let (Some(ctype), Ok(mut f)) = (media_type(&p), std::fs::File::open(&p)) else {
            return Ok(Err(ApiError(StatusCode::NOT_FOUND, "audio non conservé".into())));
        };
        let len = f.metadata()?.len();
        let resp = Response::builder().header(header::CONTENT_TYPE, ctype).header(header::ACCEPT_RANGES, "bytes");
        let Some(h) = range else {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            return Ok(Ok(resp.body(axum::body::Body::from(buf))?));
        };
        let Some((a, b)) = parse_range(&h, len) else {
            return Ok(Ok(resp
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(axum::body::Body::empty())?));
        };
        let b = b.min(a + MEDIA_CHUNK - 1);
        f.seek(SeekFrom::Start(a))?;
        let mut buf = vec![0u8; (b - a + 1) as usize];
        f.read_exact(&mut buf)?;
        Ok(Ok(resp
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {a}-{b}/{len}"))
            .body(axum::body::Body::from(buf))?))
    })
    .await?
}

#[derive(Deserialize)]
struct VoiceSet {
    i: usize,
    start: f64,
    speaker: String,
}

#[derive(Deserialize)]
struct VoiceRename {
    from: String,
    to: String,
}

#[derive(Deserialize)]
struct VoicesReq {
    #[serde(default)]
    set: Vec<VoiceSet>,
    rename: Option<VoiceRename>,
}

/// Une correction à la fois : chacune relit l'historique, le modifie et réécrit les fichiers.
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Nom de voix accepté : il s'écrit tel quel dans le dépotoir (« [01:05] Alice : … »,
/// « Voix : Alice, Moi »), d'où l'exclusion de « : , [ ] ».
fn clean_voice(s: &str) -> Result<String, ApiError> {
    let v = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if v.is_empty() || v.chars().count() > 40 || v.chars().any(|c| c.is_control() || ":,[]".contains(c)) {
        return Err(bad("nom de voix : 1 à 40 caractères, sans « : , [ ] »"));
    }
    Ok(v)
}

/// Correction des voix depuis le hub : voix de lignes précises (marquées « corrigées à la main »,
/// gardées par une nouvelle diarisation) ou nouveau nom d'une voix partout. Enregistré dans
/// l'historique, les exports du dossier de l'enregistrement et le .txt du dépotoir.
async fn voices(State(s): St, AxPath(id): AxPath<i64>, Json(r): Json<VoicesReq>) -> Result<Json<Value>, ApiError> {
    if s.replica.is_some() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "corrigez les voix sur le Mac : la réplique est remplacée à chaque synchronisation".into(),
        ));
    }
    if r.set.len() > 100_000 {
        return Err(bad("trop de lignes"));
    }
    let set =
        r.set.iter().map(|v| Ok((v.i, v.start, clean_voice(&v.speaker)?))).collect::<Result<Vec<_>, ApiError>>()?;
    let rename = match &r.rename {
        Some(x) => Some((x.from.clone(), clean_voice(&x.to)?)),
        None => None,
    };
    blocking(move || {
        let _w = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let st = Store::open()?;
        let Some(mut t) = st.transcript(id)? else {
            return Ok(Err(ApiError(StatusCode::NOT_FOUND, format!("t{id} introuvable"))));
        };
        let changed =
            || ApiError(StatusCode::CONFLICT, "le transcript a changé entre-temps : rechargez la page".into());
        for (i, start, name) in &set {
            match t.segments.get_mut(*i) {
                Some(g) if (g.start - start).abs() < 0.05 => {
                    g.speaker = Some(name.clone());
                    g.speaker_manual = true;
                }
                _ => return Ok(Err(changed())),
            }
        }
        if let Some((from, to)) = &rename {
            let mut n = 0;
            for g in t.segments.iter_mut().filter(|g| g.speaker.as_deref() == Some(from.as_str())) {
                g.speaker = Some(to.clone());
                n += 1;
            }
            if n == 0 {
                return Ok(Err(changed()));
            }
        }
        let files = crate::depot::save_voices(&s.cfg, &st, &t)?;
        Ok(Ok(Json(json!({ "ok": true, "voices": voice_counts(&t), "files": files.len() }))))
    })
    .await?
}

/// Montre le .txt du dépotoir dans le Finder.
async fn reveal(State(s): St, AxPath(id): AxPath<i64>) -> Result<Json<Value>, ApiError> {
    match crate::depot::find_by_history(&s.cfg, id) {
        Some(p) => {
            let _ = std::process::Command::new("open").arg("-R").arg(p).spawn();
            Ok(Json(json!({ "ok": true })))
        }
        None => Err(ApiError(StatusCode::NOT_FOUND, "pas de fichier dans le dépotoir".into())),
    }
}

async fn dictations(Query(q): Query<ListQ>) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let st = Store::open()?;
        let rows = st.dictations(q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()), q.limit.unwrap_or(300))?;
        Ok(Json(json!({ "dictations": rows.iter().map(|d| json!({
            "id": d.id, "date": d.created_at, "app": d.app, "profile": d.profile,
            "text": d.final_text, "raw": if d.raw_text.trim() != d.final_text.trim() { d.raw_text.as_str() } else { "" },
            "duration_ms": d.duration_ms, "latency_ms": d.latency_ms, "words": word_count(&d.final_text),
        })).collect::<Vec<_>>() })))
    })
    .await
}

// --- mots et dictionnaire ---------------------------------------------------------------------

fn squash(s: &str) -> String {
    topic::fold(s).chars().filter(|c| c.is_alphanumeric()).collect()
}

#[derive(Deserialize)]
struct WordQ {
    q: String,
}

/// Comment un mot a-t-il été transcrit ? Occurrences exactes avec leur contexte, et graphies
/// voisines trouvées dans l'historique (« kubernetis », « kuber netis », « Kubernetis »).
async fn words(State(s): St, Query(q): Query<WordQ>) -> Result<Json<Value>, ApiError> {
    let query = q.q.trim().to_string();
    if query.is_empty() || query.chars().count() > 80 {
        return Err(bad("mot attendu (80 caractères au plus)"));
    }
    blocking(move || {
        let st = Store::open()?;
        let dict = Dictionary::load().unwrap_or_default();
        // (famille, identifiant, date, texte)
        let mut corpus: Vec<(&'static str, i64, String, String)> = Vec::new();
        for d in st.dictations(None, 1_000_000)? {
            corpus.push(("dictee", d.id, d.created_at, d.final_text));
        }
        for t in st.transcripts_all()? {
            corpus.push((kind(&t.source), t.id, t.created_at, t.text));
        }
        let body = query.split_whitespace().map(regex::escape).collect::<Vec<_>>().join(r"[\s\-,']*");
        let re = Regex::new(&format!(r"(?i)(?:^|[^\p{{L}}\p{{N}}_])({body})(?:[^\p{{L}}\p{{N}}_]|$)"))
            .map_err(|e| anyhow::anyhow!("recherche : {e}"))?;
        let qk = squash(&query);
        let nq = query.split_whitespace().count().max(1);
        let mut total = 0usize;
        let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
        let mut contexts = Vec::new();
        let mut variants: HashMap<String, (f64, usize, HashMap<String, usize>)> = HashMap::new();
        for (k, id, date, text) in &corpus {
            let mut at = 0;
            while let Some(c) = re.captures_at(text, at) {
                let m = c.get(1).unwrap();
                total += 1;
                *by_kind.entry(k).or_default() += 1;
                if contexts.len() < 40 {
                    let (a, b) = (
                        floor_char(text, m.start().saturating_sub(70)),
                        ceil_char(text, (m.end() + 70).min(text.len())),
                    );
                    contexts.push(json!({
                        "kind": k, "id": id, "date": date,
                        "before": text[a..m.start()].replace('\n', " "), "hit": m.as_str(),
                        "after": text[m.end()..b].replace('\n', " "),
                    }));
                }
                at = m.end();
            }
            if qk.chars().count() < 4 {
                continue;
            }
            // graphies voisines : suites de 1 à (mots de la requête + 1) mots, comparées sans espaces
            let toks: Vec<regex::Match> = RE_TOKEN.find_iter(text).collect();
            for n in 1..=(nq + 1) {
                for w in toks.windows(n) {
                    let span = &text[w[0].start()..w[n - 1].end()];
                    if n > 1 && span.contains(['.', ',', ';', ':', '!', '?', '\n']) {
                        continue;
                    }
                    let sq = squash(span);
                    if sq == qk || sq.chars().count().abs_diff(qk.chars().count()) > 3 {
                        continue;
                    }
                    let sim = strsim::normalized_damerau_levenshtein(&sq, &qk);
                    if sim >= 0.72 {
                        let e = variants.entry(sq).or_insert((sim, 0, HashMap::new()));
                        e.1 += 1;
                        *e.2.entry(span.to_string()).or_default() += 1;
                    }
                }
            }
        }
        let mut variants: Vec<Value> = {
            let mut v: Vec<_> = variants.into_values().collect();
            v.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(b.1.cmp(&a.1)));
            v.into_iter()
                .take(15)
                .map(|(sim, n, forms)| {
                    let form = forms.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|x| x.0);
                    json!({ "form": form.unwrap_or_default(), "n": n, "similarity": (sim * 100.0).round() })
                })
                .collect()
        };
        variants.dedup_by(|a, b| a["form"] == b["form"]);
        let after =
            dictionary::apply_terms(&query, &dict, s.cfg.cleanup.fuzzy_vocabulary, s.cfg.cleanup.fuzzy_threshold);
        Ok(Json(json!({
            "query": query, "total": total, "by_kind": by_kind, "contexts": contexts, "variants": variants,
            "dictionary": {
                "becomes": if after != query { Some(after) } else { None },
                "in_vocabulary": dict.vocabulary.iter().any(|v| squash(v) == qk),
            },
        })))
    })
    .await
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
fn ceil_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn dict_json(d: &Dictionary) -> Value {
    json!({ "vocabulary": d.vocabulary, "replacements": d.replacements, "snippets": d.snippets,
            "learned": learned_log(),
            "path": crate::depot::tilde(&crate::config::dictionary_path()) })
}

/// Corrections apprises automatiquement après une dictée (`learned.json`, écrit par le démon).
fn learned_log() -> Value {
    std::fs::read_to_string(crate::config::base_dir().join("learned.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!([]))
}

async fn dict_get() -> Result<Json<Value>, ApiError> {
    blocking(|| Ok(Json(dict_json(&Dictionary::load()?)))).await
}

#[derive(Deserialize)]
struct DictOp {
    /// add_replacement, del_replacement, add_vocabulary, del_vocabulary
    op: String,
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
}

fn clean_term(s: &str, what: &str) -> Result<String, ApiError> {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() || t.chars().count() > 120 {
        return Err(bad(format!("{what} : 1 à 120 caractères attendus")));
    }
    Ok(t)
}

async fn dict_post(Json(op): Json<DictOp>) -> Result<Json<Value>, ApiError> {
    let from = clean_term(&op.from, "terme")?;
    let to = if op.op == "add_replacement" { clean_term(&op.to, "remplacement")? } else { String::new() };
    let kind = op.op.clone();
    let r = blocking(move || {
        let mut d = Dictionary::load()?;
        match kind.as_str() {
            "add_replacement" => {
                // clé en minuscules : la recherche est insensible à la casse
                d.replacements.insert(from.to_lowercase(), to);
            }
            "del_replacement" => {
                d.replacements.remove(&from);
            }
            "add_vocabulary" => {
                if !d.vocabulary.iter().any(|v| v == &from) {
                    d.vocabulary.push(from);
                }
            }
            "del_vocabulary" => d.vocabulary.retain(|v| v != &from),
            _ => return Ok(None),
        }
        d.save()?;
        Ok(Some(dict_json(&d)))
    })
    .await?;
    r.map(Json).ok_or_else(|| bad("opération inconnue"))
}

#[derive(Deserialize)]
struct TestReq {
    text: String,
}

/// Ce que le dictionnaire fait d'un texte (remplacements, casse, correction approximative).
async fn dict_test(State(s): St, Json(r): Json<TestReq>) -> Result<Json<Value>, ApiError> {
    if r.text.len() > 4000 {
        return Err(bad("texte trop long"));
    }
    blocking(move || {
        let d = Dictionary::load()?;
        let out = dictionary::apply_terms(&r.text, &d, s.cfg.cleanup.fuzzy_vocabulary, s.cfg.cleanup.fuzzy_threshold);
        Ok(Json(json!({ "out": out, "changed": out != r.text })))
    })
    .await
}

/// Comptes rendus manquants, du plus récent au plus ancien. N'affiche que des identifiants et
/// des durées (jamais de contenu) ; s'arrête après trois échecs d'affilée.
fn summarize_missing(cfg: &Config, what: &str) -> Result<()> {
    if !llm::long_tasks_available(cfg) {
        bail!("aucun LLM activé : {}", llm::HOW_TO_ENABLE);
    }
    let only_listen = match what {
        "ecoute" => true,
        "tout" => false,
        _ => bail!("--summarize-missing : « ecoute » ou « tout »"),
    };
    let st = Store::open()?;
    let todo: Vec<TranscriptText> = st
        .transcripts_all()?
        .into_iter()
        .filter(|t| t.summary.is_none() && (!only_listen || kind(&t.source) == "ecoute") && word_count(&t.text) >= 80)
        .collect();
    println!("{} compte(s) rendu(s) à rédiger", todo.len());
    // Un tier gratuit échoue souvent par à-coups (file d'attente, 504) : on continue la liste,
    // puis on repasse sur les échecs, tant qu'une passe en réussit au moins un (3 passes au plus).
    let mut pending: Vec<i64> = todo.iter().map(|t| t.id).collect();
    let mut ok = 0;
    for pass in 1..=3 {
        if pending.is_empty() {
            break;
        }
        if pass > 1 {
            println!("passe {pass} : {} à reprendre", pending.len());
        }
        let mut failed = Vec::new();
        let n = pending.len();
        for (i, id) in pending.iter().copied().enumerate() {
            let t0 = Instant::now();
            let Some(t) = st.transcript(id)? else { continue };
            let res = llm::summarize(cfg, &t.text(), "resume")
                .and_then(|out| if out.trim().is_empty() { Err(anyhow::anyhow!("réponse vide")) } else { Ok(out) });
            match res {
                Ok(out) => {
                    // relu juste avant d'écrire : le transcript a pu changer pendant l'appel (voix, suppression)
                    let Some(mut fresh) = st.transcript(id)? else { continue };
                    fresh.summary = Some(out.trim().to_string());
                    st.update_transcript(&fresh)?;
                    if let Some(p) = crate::depot::find_by_history(cfg, id) {
                        add_summary_to_depot(&p, out.trim())?;
                    }
                    ok += 1;
                    println!("[{}/{n}] t{id} OK {:.0} s", i + 1, t0.elapsed().as_secs_f64());
                }
                Err(e) => {
                    failed.push(id);
                    println!(
                        "[{}/{n}] t{id} ÉCHEC {:.0} s : {}",
                        i + 1,
                        t0.elapsed().as_secs_f64(),
                        crate::truncate(&format!("{e:#}"), 90)
                    );
                }
            }
        }
        if failed.len() == n {
            println!("aucune réponse sur cette passe : arrêt");
            pending = failed;
            break;
        }
        pending = failed;
    }
    println!("{ok} compte(s) rendu(s) rédigé(s), {} en échec", pending.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_reference() {
        assert_eq!(super::b64(b""), "");
        assert_eq!(super::b64(b"f"), "Zg==");
        assert_eq!(super::b64(b"fo"), "Zm8=");
        assert_eq!(super::b64(b"foo"), "Zm9v");
        assert_eq!(super::b64(b"foobar"), "Zm9vYmFy");
    }

    use super::*;

    #[test]
    fn kinds_from_source() {
        assert_eq!(kind("écoute continue"), "ecoute");
        assert_eq!(kind("/x/2026-11-09_16h5334_tel/telephone.aac"), "telephone");
        assert_eq!(kind("/x/2026-11-10_09h1137/enregistrement.wav"), "reunion");
        assert_eq!(kind("/tmp/cours.mp4"), "fichier");
    }

    #[test]
    fn extract_keeps_recurring_topics_in_order() {
        let text = "Bonjour à tous. On commence par le budget du projet Atlas cette année. \
Euh, oui. Ensuite le budget dépend surtout du planning de recette du projet Atlas. \
Il fait beau dehors aujourd'hui je trouve vraiment. Le planning de recette glisse de deux semaines à cause du budget.";
        let e = extract(text, 2);
        assert_eq!(e.len(), 2, "{e:?}");
        assert!(e.iter().all(|l| l.contains("budget")), "{e:?}");
        assert!(text.find(&e[0]).unwrap() < text.find(&e[1]).unwrap());
    }

    #[test]
    fn freq_ignores_stopwords_and_merges_case() {
        let mut f = Freq::default();
        f.add("Le budget, alors le Budget et encore le budget. Voilà.");
        let top = f.top(5);
        assert_eq!(top.len(), 1, "{top:?}");
        assert_eq!(top[0]["w"], "budget");
        assert_eq!(top[0]["n"], 3);
    }

    #[test]
    fn summary_inserted_before_transcription() {
        let dir = std::env::temp_dir().join(format!("vocscript-hub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.txt");
        std::fs::write(&p, "Sujet : x\nDate  : y\n\n=== Transcription ===\n\n[00:00] bonjour\n").unwrap();
        add_summary_to_depot(&p, "Résumé un.").unwrap();
        add_summary_to_depot(&p, "Résumé deux.").unwrap();
        let s = std::fs::read_to_string(&p).unwrap();
        assert_eq!(
            s,
            "Sujet : x\nDate  : y\n\n=== Compte rendu ===\n\nRésumé deux.\n\n=== Transcription ===\n\n[00:00] bonjour\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
