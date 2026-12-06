//! vocscript — dictée vocale et transcription 100 % locales.

// Fils de traitement et rappels audio : signatures longues assumées.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

mod app_api;
mod asr;
mod audio;
mod bench;
mod config;
mod depot;
mod diarize;
mod dictate;
mod export;
mod hub;
mod listen;
mod logstamp;
mod mcp;
mod netguard;
mod pipeline;
mod record;
mod server;
mod settings;
mod skill;
mod store;
mod text;
mod update;
mod watch;

use anyhow::{Context, Result, bail};
use asr::whisper::Engine;
use clap::{Args, Parser, Subcommand};
use config::{Config, Dictionary};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "vocscript", version, about = "Dictée vocale et transcription 100 % locales (Whisper / Metal)", long_about = None)]
struct Cli {
    /// Fichier de configuration (défaut : ~/Library/Application Support/vocscript/config.toml)
    #[arg(long, global = true, env = "VOCSCRIPT_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Transcrit des fichiers audio/vidéo, des dossiers ou des URL (yt-dlp).
    #[command(visible_alias = "t")]
    Transcribe(TranscribeArgs),
    /// Démon de dictée : raccourci global, insertion au curseur, icône dans la barre des menus.
    Dictate(dictate::DictateArgs),
    /// Enregistre le micro (et l'audio système via un périphérique de bouclage), avec aperçu en direct.
    Record(record::RecordArgs),
    /// Écoute continue : chaque conversation est transcrite et déposée dans le dépôt ;
    /// l'audio n'est jamais écrit sur le disque.
    Listen(listen::ListenArgs),
    /// Diarisation (qui parle ?) avec un seul micro : étiquette les voix d'une transcription de
    /// l'historique (t<ID>, audio conservé) et met à jour exports et dépôt.
    Diarize {
        /// t<ID> de l'historique, ou fichier audio (affiche alors les tours de parole).
        target: String,
        /// Nombre de voix s'il est connu (sinon estimé).
        #[arg(short = 'n', long = "voix")]
        speakers: Option<usize>,
        /// Nombre de voix estimé : similarité au-delà de laquelle deux voix n'en font qu'une
        /// (défaut 0,8 ; plus haut = plus de voix).
        #[arg(long)]
        seuil: Option<f32>,
        /// Affiche le résultat sans rien modifier.
        #[arg(long)]
        dry_run: bool,
    },
    /// Empreinte vocale de l'utilisateur, pour que la diarisation l'appelle « Moi ».
    Voix {
        #[command(subcommand)]
        cmd: VoixCmd,
    },
    /// Surveille des dossiers et transcrit automatiquement les nouveaux fichiers.
    Watch(watch::WatchArgs),
    /// API HTTP locale (dont endpoint compatible OpenAI /v1/audio/transcriptions).
    Serve(server::ServeArgs),
    /// Hub web local (127.0.0.1) : transcripts, écoute passive, statistiques, correction de mots.
    Hub(hub::HubArgs),
    /// Diagnostic : ce que l'API Accessibilité laisse lire du champ actif d'une application
    /// (longueurs seulement, jamais le contenu).
    #[command(hide = true)]
    AxProbe {
        /// PID de l'application (défaut : celle qui a le focus).
        #[arg(long)]
        pid: Option<i32>,
        /// Texte à chercher dans le champ.
        #[arg(long)]
        find: Option<String>,
        /// Demande d'abord à l'application de publier son contenu (Electron).
        #[arg(long)]
        manual: bool,
    },
    /// Serveur MCP (stdio) pour Claude Code, Claude Desktop, Codex...
    Mcp,
    /// Gestion des modèles Whisper.
    Models {
        #[command(subcommand)]
        cmd: ModelsCmd,
    },
    /// Liste les périphériques d'entrée audio.
    Devices {
        /// Teste un micro (fragment du nom ; seul : micro par défaut) : niveaux toutes les 500 ms
        /// et verdict (aucun échantillon, silence numérique, voix trop faible, OK). Pour mesurer
        /// avec la permission micro de vocscript : `open -n -W --stdout f ~/Applications/vocscript.app --args devices --test …`.
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        test: Option<String>,
        /// Durée du test, en secondes.
        #[arg(long, default_value_t = 6.0)]
        seconds: f64,
        /// Enregistre la prise du test (WAV 16 kHz mono).
        #[arg(long)]
        save: Option<PathBuf>,
    },
    /// Dictionnaire personnel : vocabulaire, remplacements, snippets.
    Dict {
        #[command(subcommand)]
        cmd: DictCmd,
    },
    /// Historique des dictées et transcriptions (recherche plein texte).
    History {
        #[command(subcommand)]
        cmd: HistoryCmd,
    },
    /// Applique le post-traitement de dictée à un texte (test des profils).
    Clean {
        text: String,
        #[arg(short, long)]
        profile: Option<String>,
        #[arg(long, default_value = "")]
        app: String,
    },
    /// Résumé / actions / chapitres d'une transcription via LLM (local par défaut).
    Summarize {
        /// Identifiant d'historique ou fichier .json exporté.
        target: String,
        /// resume | actions | chapitres | titre | email | consigne libre
        #[arg(short, long, default_value = "resume")]
        kind: String,
        /// Enregistre la synthèse dans l'historique.
        #[arg(long)]
        save: bool,
    },
    /// Calcule WER/CER entre une référence et une hypothèse (fichiers texte).
    Wer {
        reference: PathBuf,
        hypothesis: PathBuf,
        /// Fichier de termes critiques (un par ligne).
        #[arg(long)]
        terms: Option<PathBuf>,
        /// Affiche l'alignement mot à mot.
        #[arg(long)]
        diff: bool,
    },
    /// Banc d'essai reproductible (WER, CER, latence, termes critiques) sur un corpus.
    Bench(bench::BenchArgs),
    /// Configuration.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Diagnostic : modèles, micro, permissions, ffmpeg, LLM, mode local.
    Doctor,
    /// Skill « vocscript-depot » pour vos agents IA (Claude Code, Codex…) : où trouver le dépôt
    /// des transcriptions et comment le lire.
    Skill {
        #[command(subcommand)]
        cmd: SkillCmd,
    },
    /// Crée vocscript.app (barre des menus) pour lancer la dictée hors terminal et à la connexion.
    InstallApp {
        /// Dossier de destination.
        #[arg(long, default_value = "~/Applications")]
        dir: String,
        /// Lance la dictée à chaque connexion et la relance si elle plante (LaunchAgent ;
        /// « Quitter vocscript » l'arrête jusqu'à la prochaine connexion).
        #[arg(long)]
        login: bool,
        /// Lance aussi `vocscript serve` en tâche de fond à chaque connexion (LaunchAgent).
        #[arg(long)]
        serve: bool,
        /// Construit seulement l'application (signée), sans toucher aux agents de connexion :
        /// pour une release (`--dir dist --bundle-only`).
        #[arg(long, conflicts_with_all = ["login", "serve"])]
        bundle_only: bool,
    },
}

#[derive(Args, Clone)]
pub struct TranscribeArgs {
    /// Fichiers, dossiers ou URL.
    #[arg(required = true)]
    inputs: Vec<String>,
    #[arg(short, long)]
    model: Option<String>,
    /// Langue (fr, en, auto...).
    #[arg(short, long)]
    language: Option<String>,
    /// Traduit vers l'anglais (modèles non turbo recommandés).
    #[arg(long)]
    translate: bool,
    /// Formats de sortie : txt,srt,vtt,json,md,html,csv,docx
    #[arg(short, long, value_delimiter = ',')]
    formats: Vec<String>,
    /// Dossier de sortie (défaut : à côté du fichier source).
    #[arg(short, long)]
    output_dir: Option<PathBuf>,
    /// Écrit un seul format sur la sortie standard au lieu de fichiers.
    #[arg(long)]
    stdout: Option<String>,
    /// Début (ex. 90, 1:30, 01:02:03).
    #[arg(long)]
    from: Option<String>,
    /// Fin.
    #[arg(long)]
    to: Option<String>,
    /// Attribue chaque canal (stéréo) à un intervenant : "Moi,Interlocuteur".
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    channels: Option<String>,
    /// Diarisation : étiquette les voix (une seule source). --voix N si le nombre est connu.
    #[arg(long)]
    diarize: bool,
    #[arg(long = "voix")]
    speakers: Option<usize>,
    /// Horodatage au mot (JSON).
    #[arg(long)]
    words: bool,
    /// Longueur max d'un sous-titre (caractères).
    #[arg(long)]
    max_chars: Option<usize>,
    /// Marque les pauses plus longues que N secondes.
    #[arg(long)]
    pauses: Option<f64>,
    /// Horodatages dans le TXT.
    #[arg(long)]
    timestamps: bool,
    /// Contexte / vocabulaire supplémentaire pour Whisper.
    #[arg(long, default_value = "")]
    prompt: String,
    /// Mode rapide (décodage glouton) au lieu du beam search.
    #[arg(long)]
    fast: bool,
    #[arg(long)]
    no_vad: bool,
    /// Ajoute une synthèse LLM (resume, actions, chapitres...).
    #[arg(long)]
    summary: Option<String>,
    #[arg(long)]
    title: Option<String>,
    /// N'enregistre pas dans l'historique.
    #[arg(long)]
    no_history: bool,
    /// Dépose aussi la transcription complète dans le dépôt ([recorder] depot),
    /// nommée « AAAA-MM-JJ_HHhMM_sujet.txt ».
    #[arg(long)]
    depot: bool,
    /// Autorise le téléchargement d'URL malgré le mode local strict.
    #[arg(long)]
    allow_network: bool,
    /// Ignore les fichiers déjà transcrits (sortie existante).
    #[arg(long)]
    skip_existing: bool,
}

#[derive(Subcommand)]
enum ModelsCmd {
    /// Catalogue et modèles installés.
    List,
    /// Télécharge un modèle du catalogue (ou une URL), avec vérification SHA-256.
    Download {
        name: String,
        #[arg(long)]
        force: bool,
    },
    /// Supprime un modèle installé.
    Remove { name: String },
    /// Affiche le dossier des modèles.
    Path,
}

#[derive(Subcommand)]
enum VoixCmd {
    /// Apprend ta voix depuis une transcription diarisée : vocscript voix moi t12 "Voix 2"
    /// (ou depuis un fichier audio où tu parles seul : vocscript voix moi note.wav).
    Moi {
        target: String,
        /// Nom de la voix qui est la tienne dans cette transcription.
        voix: Option<String>,
        /// Remplace l'empreinte au lieu de l'affiner.
        #[arg(long)]
        remplacer: bool,
    },
    /// État de l'empreinte enregistrée.
    Statut,
    /// Supprime l'empreinte.
    Oublier,
}

#[derive(Subcommand)]
enum DictCmd {
    List,
    /// Ajoute des termes au vocabulaire.
    Add {
        terms: Vec<String>,
    },
    /// Ajoute un remplacement : vocscript dict replace "mimi katz" "Mimikatz"
    Replace {
        from: String,
        to: String,
    },
    /// Ajoute un snippet : vocscript dict snippet "ma signature" "Cordialement,\nM."
    Snippet {
        trigger: String,
        text: String,
    },
    /// Supprime un terme, un remplacement ou un snippet.
    Remove {
        key: String,
    },
    /// Importe un fichier texte (un terme par ligne, ou « source => cible »).
    Import {
        file: PathBuf,
    },
    /// Exporte le dictionnaire au format importable.
    Export,
}

#[derive(Subcommand)]
enum HistoryCmd {
    /// Dictées récentes ou recherche.
    Dictations {
        #[arg(short, long)]
        query: Option<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Transcriptions récentes ou recherche.
    Transcripts {
        #[arg(short, long)]
        query: Option<String>,
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Affiche une transcription dans un format donné.
    Show {
        id: i64,
        #[arg(short, long, default_value = "txt")]
        format: String,
    },
    /// Exporte une transcription de l'historique vers des fichiers.
    Export {
        id: i64,
        #[arg(short, long, value_delimiter = ',', default_value = "md")]
        formats: Vec<String>,
        #[arg(short, long, default_value = ".")]
        output_dir: PathBuf,
    },
    /// Re-transcrit l'audio conservé d'une dictée (avec un autre modèle/profil).
    Redo {
        id: i64,
        #[arg(short, long)]
        model: Option<String>,
        #[arg(short, long)]
        profile: Option<String>,
    },
    /// Supprime une entrée (t<ID> pour une transcription, d<ID> pour une dictée).
    Delete {
        key: String,
        /// Supprime aussi le .txt du dépôt et le dossier de l'enregistrement (audio, exports).
        #[arg(long)]
        files: bool,
    },
    /// Statistiques (volume, latence p50/p95).
    Stats,
    /// Applique la politique de conservation.
    Purge,
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Installe (ou met à jour) le skill chez chaque agent IA présent sur ce Mac.
    Install,
    /// Retire le skill partout où vocscript l'a installé.
    Uninstall,
    /// Affiche où le skill est installé.
    Status,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Écrit une configuration commentée (n'écrase pas sans --force).
    Init {
        #[arg(long)]
        force: bool,
    },
    Path,
    /// Affiche la configuration effective.
    Show,
}

/// Lancé depuis vocscript.app sans argument : démarre directement le démon de dictée.
fn launched_from_bundle() -> bool {
    std::env::args().len() == 1
        && std::env::current_exe().map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/")).unwrap_or(false)
}

fn main() {
    // Toute panique est journalisée (fil, message, emplacement) avant d'être éventuellement
    // rattrapée : sans cela, un fil d'arrière-plan qui meurt ne laisse aucune trace.
    std::panic::set_hook(Box::new(|info| {
        let th = std::thread::current();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panique".into());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        eprintln!("erreur interne (fil « {} ») : {msg} [{at}]", th.name().unwrap_or("?"));
    }));
    let bundle = launched_from_bundle();
    let cli = if bundle {
        redirect_stderr_to_log();
        Cli::parse_from(["vocscript", "dictate"])
    } else {
        Cli::parse()
    };
    // Service lancé par launchd (journal dans un fichier) : lignes datées, comme en mode app.
    if matches!(cli.cmd, Cmd::Serve(_)) && !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        let _ = logstamp::install_on_stderr();
    }
    if let Err(e) = run(cli) {
        eprintln!("erreur : {e:#}");
        if bundle {
            dictate::fatal_alert(
                "vocscript n'a pas pu démarrer",
                &format!("{e:#}\n\nDétails : ~/Library/Logs/vocscript.log"),
            );
        }
        std::process::exit(1);
    }
}

pub fn load_config(path: &Option<PathBuf>) -> Result<Config> {
    match path {
        Some(p) => Config::load_from(p),
        None => Config::load(),
    }
}

/// Charge le moteur Whisper (modèle de la config ou surcharge).
pub fn load_engine(cfg: &Config, model: Option<&str>) -> Result<Engine> {
    let name = model.unwrap_or(&cfg.general.model);
    let path = asr::models::resolve(name)?;
    eprintln!("modèle : {} ({})", asr::models::display_name(&path), if cfg.general.use_gpu { "Metal" } else { "CPU" });
    let e = Engine::load(&path, cfg.general.use_gpu)?;
    if cfg.general.vad && !e.has_vad() {
        eprintln!(
            "astuce : VAD indisponible, installez-le avec `vocscript models download {}`",
            asr::models::VAD_MODEL
        );
    }
    Ok(e)
}

fn run(cli: Cli) -> Result<()> {
    let cfg = load_config(&cli.config)?;
    match cli.cmd {
        Cmd::Transcribe(a) => cmd_transcribe(&cfg, a),
        Cmd::Dictate(a) => dictate::run(cfg, a),
        Cmd::Record(a) => record::run(&cfg, a),
        Cmd::Listen(a) => listen::run_cli(&cfg, a),
        Cmd::Diarize { target, speakers, seuil, dry_run } => cmd_diarize(&cfg, &target, speakers, seuil, dry_run),
        Cmd::Voix { cmd } => cmd_voix(&cfg, cmd),
        Cmd::Watch(a) => watch::run(&cfg, a),
        Cmd::Serve(a) => server::run(cfg, a),
        Cmd::Hub(a) => hub::run(cfg, a),
        Cmd::AxProbe { pid, find, manual } => {
            use dictate::ax;
            println!("accessibilité accordée : {}", dictate::accessibility_trusted());
            let Some(pid) = pid.or_else(ax::focused_app_pid) else { anyhow::bail!("aucune application au focus") };
            if manual {
                println!("demande de contenu : {}", ax::request_web_content(pid));
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
            match ax::focused(pid) {
                Some(f) => {
                    let v = f.value.as_deref();
                    println!(
                        "pid {pid} · rôle {} · texte : {}",
                        f.role,
                        v.map(|v| format!("{} caractères", v.chars().count())).unwrap_or("aucun".into())
                    );
                    if let (Some(needle), Some(v)) = (find, v) {
                        println!("« {needle} » trouvé : {}", v.contains(&needle));
                    }
                }
                None => println!("pid {pid} · aucun élément au focus lisible"),
            }
            Ok(())
        }
        Cmd::Mcp => mcp::run(cfg),
        Cmd::Models { cmd } => cmd_models(cmd),
        Cmd::Devices { test, seconds, save } => {
            for d in audio::capture::list_input_devices()? {
                println!("{} {}  ({} canaux, {} Hz)", if d.is_default { "*" } else { " " }, d.name, d.channels, d.rate);
            }
            match test {
                Some(hint) => mic_test(&hint, seconds, save.as_deref()),
                None => Ok(()),
            }
        }
        Cmd::Dict { cmd } => cmd_dict(cmd),
        Cmd::History { cmd } => cmd_history(&cfg, cmd),
        Cmd::Clean { text, profile, app } => {
            let dict = Dictionary::load()?;
            let profile = profile.unwrap_or_else(|| cfg.dictation.profile.clone());
            let p = text::process_dictation(&cfg, &dict, &text, &profile, &app, &cfg.general.language);
            if let Some(e) = p.llm_error {
                eprintln!("LLM : {e}");
            }
            println!("{}", p.text);
            Ok(())
        }
        Cmd::Summarize { target, kind, save } => cmd_summarize(&cfg, &target, &kind, save),
        Cmd::Wer { reference, hypothesis, terms, diff } => cmd_wer(&reference, &hypothesis, terms.as_deref(), diff),
        Cmd::Bench(a) => bench::run(&cfg, a),
        Cmd::Config { cmd } => cmd_config(&cfg, cmd),
        Cmd::Doctor => cmd_doctor(&cfg),
        Cmd::Skill { cmd } => cmd_skill(&cfg, cmd),
        Cmd::InstallApp { dir, login, serve, bundle_only } => cmd_install_app(&cfg, &dir, login, serve, bundle_only),
    }
}

/// En mode app, les messages vont dans ~/Library/Logs/vocscript.log (ou `$VOCSCRIPT_LOG`), une
/// ligne datée par message. Le fichier n'est lisible que par son propriétaire.
fn redirect_stderr_to_log() {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let p = logstamp::log_path();
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&p) {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            // Le tube horodaté d'abord ; s'il ne peut pas être créé, écriture directe comme avant.
            if let Ok(dest) = f.try_clone()
                && logstamp::install(dest).is_ok()
            {
                return;
            }
            unsafe {
                libc::dup2(f.as_raw_fd(), 2);
            }
            std::mem::forget(f);
        }
    }
}

const SERVE_AGENT: &str = "dev.vocscript.serve";
const DICTATE_AGENT: &str = config::BUNDLE_ID;

fn agent_plist(label: &str) -> PathBuf {
    config::expand_tilde(&format!("~/Library/LaunchAgents/{label}.plist"))
}

/// (Re)charge un LaunchAgent dans la session graphique.
fn load_agent(label: &str, path: &Path) -> Result<()> {
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    let target = format!("{domain}/{label}");
    let launchctl = |args: &[&str]| std::process::Command::new("launchctl").args(args).output();
    let _ = launchctl(&["bootout", &target]);
    // `bootout` rend la main avant que le service soit retiré : un `bootstrap` trop tôt échoue
    // (« 5: Input/output error »).
    let t0 = std::time::Instant::now();
    while launchctl(&["print", &target]).is_ok_and(|o| o.status.success()) && t0.elapsed().as_secs() < 10 {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let mut last = String::new();
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let o = std::process::Command::new("launchctl").args(["bootstrap", &domain]).arg(path).output()?;
        if o.status.success() {
            return Ok(());
        }
        last = String::from_utf8_lossy(&o.stderr).trim().to_string();
    }
    bail!("launchctl bootstrap {label} : {last}")
}

/// LaunchAgent du démon de dictée : lancé à la connexion, relancé après un plantage (pas après
/// « Quitter vocscript », qui sort normalement). Sans argument, le binaire de l'app démarre la dictée
/// et écrit son journal dans ~/Library/Logs/vocscript.log.
fn install_dictation_agent(bin: &Path) -> Result<()> {
    let mut env = String::new();
    if let Ok(h) = std::env::var("VOCSCRIPT_HOME") {
        env = format!(
            "  <key>EnvironmentVariables</key><dict><key>VOCSCRIPT_HOME</key><string>{}</string></dict>\n",
            xml_escape(&h)
        );
    }
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{DICTATE_AGENT}</string>
  <key>ProgramArguments</key><array><string>{bin}</string></array>
{env}  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#,
        bin = xml_escape(&bin.display().to_string()),
    );
    let path = agent_plist(DICTATE_AGENT);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, plist)?;
    load_agent(DICTATE_AGENT, &path)?;
    eprintln!("dictée lancée à chaque connexion et relancée après un plantage ({})", depot::tilde(&path));
    Ok(())
}

fn serve_agent_plist() -> PathBuf {
    agent_plist(SERVE_AGENT)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// LaunchAgent qui garde `vocscript serve` lancé (connexion, plantage, adresse Tailscale absente).
fn install_serve_agent(cfg: &Config, bin: &Path) -> Result<()> {
    let host = cfg.server.bind.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']'])).unwrap_or(&cfg.server.bind);
    let (token_set, wanted) = (!cfg.server.token.is_empty(), "server.token");
    if !netguard::is_loopback_host(host) && !token_set {
        bail!("[server] bind = {} sans jeton : définissez {wanted} avant --serve", cfg.server.bind);
    }
    let log = config::expand_tilde("~/Library/Logs/vocscript-serve.log");
    let mut env = String::new();
    if let Ok(h) = std::env::var("VOCSCRIPT_HOME") {
        env = format!(
            "  <key>EnvironmentVariables</key><dict><key>VOCSCRIPT_HOME</key><string>{}</string></dict>\n",
            xml_escape(&h)
        );
    }
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{SERVE_AGENT}</string>
  <key>ProgramArguments</key><array><string>{bin}</string><string>serve</string></array>
{env}  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        bin = xml_escape(&bin.display().to_string()),
        log = xml_escape(&log.display().to_string()),
    );
    let path = serve_agent_plist();
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, plist)?;
    load_agent(SERVE_AGENT, &path)?;
    eprintln!("vocscript serve lancé à chaque connexion ({}) ; journal : {}", cfg.server.bind, log.display());
    Ok(())
}

/// Certificat de signature local (voir README) : avec lui, macOS identifie l'app par ce certificat
/// et non par l'empreinte du binaire, donc Accessibilité et micro restent autorisés après une mise à jour.
const LOCAL_SIGN_IDENTITY: &str = "vocscript local";

/// Identité de signature : `$VOCSCRIPT_SIGN_IDENTITY`, sinon « vocscript local » s'il est dans le
/// trousseau, sinon ad hoc (« - » : autorisations à redonner après chaque mise à jour).
fn sign_identity() -> String {
    if let Ok(id) = std::env::var("VOCSCRIPT_SIGN_IDENTITY")
        && !id.trim().is_empty()
    {
        return id;
    }
    let found = std::process::Command::new("security")
        .args(["find-identity", "-p", "codesigning"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{LOCAL_SIGN_IDENTITY}\"")));
    if found { LOCAL_SIGN_IDENTITY.into() } else { "-".into() }
}

fn cmd_skill(cfg: &Config, cmd: SkillCmd) -> Result<()> {
    match cmd {
        SkillCmd::Install => {
            for d in skill::install(cfg)? {
                println!("installé : {}", d.display());
            }
        }
        SkillCmd::Uninstall => {
            let done = skill::uninstall()?;
            if done.is_empty() {
                println!("le skill n'était installé nulle part");
            }
            for d in done {
                println!("retiré : {}", d.display());
            }
        }
        SkillCmd::Status => {
            for t in skill::targets() {
                let state = if t.installed {
                    "installé"
                } else if t.foreign {
                    "un autre skill porte ce nom (laissé tel quel)"
                } else if t.present {
                    "non installé"
                } else {
                    "agent absent"
                };
                println!("{:<18} {state:<12} {}", t.agent, t.dir.display());
            }
        }
    }
    Ok(())
}

/// Identifiant (CFBundleIdentifier) d'une app déjà installée, s'il se lit.
fn bundle_id_of(app: &Path) -> Option<String> {
    let text = std::fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
    let after = text.split_once("<key>CFBundleIdentifier</key>")?.1;
    let value = after.split_once("<string>")?.1.split_once("</string>")?.0.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn sign_app(app: &Path) {
    let codesign =
        |id: &str| std::process::Command::new("codesign").args(["--force", "--deep", "-s", id]).arg(app).output();
    let id = sign_identity();
    if id != "-" {
        match codesign(&id) {
            Ok(o) if o.status.success() => {
                eprintln!("signature : {id} (les autorisations macOS tiennent entre les mises à jour)");
                return;
            }
            Ok(o) => eprintln!("signature « {id} » impossible : {}", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => eprintln!("codesign introuvable : {e}"),
        }
    }
    match codesign("-") {
        Ok(o) if o.status.success() => {
            eprintln!("signature ad hoc : OK (Accessibilité et micro à réautoriser après chaque mise à jour)")
        }
        Ok(o) => eprintln!("signature ad hoc impossible : {}", String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => eprintln!("codesign introuvable : {e}"),
    }
}

/// Icône de l'application, embarquée dans le binaire : `install-app` construit le bundle à partir
/// du seul exécutable. Source : assets/icon/vocscript.svg (scripts/make-icon.sh la régénère).
const APP_ICON: &[u8] = include_bytes!("../assets/icon/vocscript.icns");

fn cmd_install_app(cfg: &Config, dir: &str, login: bool, serve: bool, bundle_only: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let app = config::expand_tilde(dir).join("vocscript.app");
    // Une app d'un autre identifiant (version publiée ↔ version compilée avec d'autres options) n'est pas
    // remplacée sans le vouloir : elle perdrait ses autorisations et son LaunchAgent.
    if let Some(other) = bundle_id_of(&app).filter(|id| id != config::BUNDLE_ID)
        && std::env::var("VOCSCRIPT_FORCE").as_deref() != Ok("1")
    {
        bail!(
            "{} est une autre version de vocscript ({other}, celle-ci est {}). Choisissez un autre dossier (--dir) ou relancez avec VOCSCRIPT_FORCE=1 pour la remplacer.",
            app.display(),
            config::BUNDLE_ID
        );
    }
    let macos = app.join("Contents/MacOS");
    std::fs::create_dir_all(&macos)?;
    // Copie puis renommage : écraser en place un binaire en cours d'exécution (démon, serve) le
    // ferait tuer par macOS (signature invalidée).
    let bin = macos.join("vocscript");
    let tmp = macos.join(".vocscript.new");
    std::fs::copy(&exe, &tmp).context("copie du binaire")?;
    std::fs::rename(&tmp, &bin).context("remplacement du binaire")?;
    let resources = app.join("Contents/Resources");
    std::fs::create_dir_all(&resources)?;
    std::fs::write(resources.join("vocscript.icns"), APP_ICON).context("icône de l'application")?;
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>vocscript</string>
  <key>CFBundleDisplayName</key><string>vocscript</string>
  <key>CFBundleIdentifier</key><string>{id}</string>
  <key>CFBundleExecutable</key><string>vocscript</string>
  <key>CFBundleIconFile</key><string>vocscript</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{v}</string>
  <key>CFBundleVersion</key><string>{v}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>vocscript transcrit votre voix localement, sans envoi réseau.</string>
  <key>NSAppleEventsUsageDescription</key><string>vocscript insère le texte dicté dans l'application active.</string>
</dict>
</plist>
"#,
        v = env!("CARGO_PKG_VERSION"),
        id = config::BUNDLE_ID,
    );
    std::fs::write(app.join("Contents/Info.plist"), plist)?;
    sign_app(&app);
    // Date du bundle rafraîchie : le Finder relit l'icône au lieu de garder l'ancienne en cache.
    if let Ok(f) = std::fs::File::open(&app) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
    println!("{}", app.display());
    if bundle_only {
        return Ok(());
    }
    if login {
        install_dictation_agent(&bin)?;
    } else if agent_plist(DICTATE_AGENT).exists() {
        // Recharger plutôt que `kickstart -k` : macOS lie l'agent à la signature du binaire
        // (contrainte de lancement) ; l'ancien enregistrement refuserait le nouveau binaire pendant
        // ~30 s (« Launch Constraint Violation »).
        load_agent(DICTATE_AGENT, &agent_plist(DICTATE_AGENT))?;
        eprintln!("dictée redémarrée sur le nouveau binaire");
    }
    if serve {
        install_serve_agent(cfg, &bin)?;
    } else if serve_agent_plist().exists() {
        // Mise à jour : le serveur déjà installé redémarre sur le nouveau binaire (voir plus haut).
        load_agent(SERVE_AGENT, &serve_agent_plist())?;
        eprintln!("vocscript serve redémarré sur le nouveau binaire");
    }
    eprintln!(
        "Étapes suivantes :\n  1. open \"{}\"  (icône micro dans la barre des menus)\n  2. Autorisez le micro, puis ajoutez vocscript dans Réglages > Confidentialité > Accessibilité\n  3. Journal : ~/Library/Logs/vocscript.log\nAprès une mise à jour du binaire, relancez `vocscript install-app`.",
        app.display()
    );
    Ok(())
}

/// Développe dossiers et URL en une liste de fichiers à traiter.
fn expand_inputs(cfg: &Config, inputs: &[String], allow_network: bool) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for i in inputs {
        if i.starts_with("http://") || i.starts_with("https://") {
            files.push(pipeline::fetch_url(i, cfg, allow_network)?);
            continue;
        }
        let p = config::expand_tilde(i);
        if p.is_dir() {
            let mut v: Vec<PathBuf> = walk(&p).into_iter().filter(|f| audio::decode::is_media_file(f)).collect();
            v.sort();
            files.extend(v);
        } else if p.is_file() {
            files.push(p);
        } else {
            bail!("introuvable : {i}");
        }
    }
    Ok(files)
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false) {
                continue;
            }
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

pub fn build_request(cfg: &Config, a: &TranscribeArgs) -> Result<pipeline::Request> {
    let mut req = pipeline::Request::from_config(cfg);
    if let Some(l) = &a.language {
        req.language = Config::language_opt(l);
    }
    req.translate = a.translate;
    req.prompt = a.prompt.clone();
    req.word_timestamps = a.words;
    if let Some(m) = a.max_chars {
        req.max_chars = m;
    }
    if a.fast {
        req.beam_size = 0;
    }
    if a.no_vad {
        req.vad = false;
    }
    req.from = a.from.as_deref().map(|s| asr::parse_ts(s).context("--from invalide")).transpose()?;
    req.to = a.to.as_deref().map(|s| asr::parse_ts(s).context("--to invalide")).transpose()?;
    req.title = a.title.clone();
    req.channel_speakers = a.channels.as_ref().map(|c| {
        if c.trim().is_empty() {
            cfg.transcribe.channel_speakers.clone()
        } else {
            c.split(',').map(|s| s.trim().to_string()).collect()
        }
    });
    req.diarize = a.diarize || a.speakers.is_some();
    req.speakers = a.speakers;
    Ok(req)
}

fn cmd_transcribe(cfg: &Config, a: TranscribeArgs) -> Result<()> {
    let files = expand_inputs(cfg, &a.inputs, a.allow_network)?;
    if files.is_empty() {
        bail!("aucun fichier audio/vidéo à transcrire");
    }
    let formats = if a.formats.is_empty() {
        export::parse_formats(&cfg.transcribe.formats)?
    } else {
        export::parse_formats(&a.formats)?
    };
    if let Some(f) = &a.stdout {
        export::parse_formats(std::slice::from_ref(f))?;
    }
    let req = build_request(cfg, &a)?;
    let eo = export::ExportOptions {
        timestamps_in_txt: a.timestamps,
        pause_marker_s: a.pauses.unwrap_or(cfg.transcribe.pause_marker_s),
    };
    let dict = Dictionary::load()?;
    let engine = load_engine(cfg, a.model.as_deref())?;
    let store = if a.no_history || !cfg.history.enabled { None } else { Some(store::Store::open()?) };
    let n = files.len();
    let mut failures = 0;
    for (i, f) in files.iter().enumerate() {
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("transcription").to_string();
        let out_dir = a
            .output_dir
            .clone()
            .or_else(|| {
                (!cfg.transcribe.output_dir.is_empty()).then(|| config::expand_tilde(&cfg.transcribe.output_dir))
            })
            .unwrap_or_else(|| f.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")));
        if a.skip_existing
            && a.stdout.is_none()
            && formats.iter().all(|fmt| out_dir.join(format!("{stem}.{fmt}")).exists())
        {
            eprintln!("[{}/{}] déjà transcrit : {}", i + 1, n, f.display());
            continue;
        }
        let pb = indicatif::ProgressBar::new(100);
        pb.set_style(
            indicatif::ProgressStyle::with_template("{prefix} {bar:30} {pos:>3}% {elapsed_precise} {msg}").unwrap(),
        );
        pb.set_prefix(format!("[{}/{}]", i + 1, n));
        pb.set_message(f.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string());
        let pbc = pb.clone();
        let progress: pipeline::Progress = Box::new(move |p| pbc.set_position(p.clamp(0, 100) as u64));
        // Essai caché de la cession aux dictées (démon) : VOCSCRIPT_YIELD_TEST=1 cède à chaque
        // fenêtre de 30 s, sans rien à servir (le texte doit rester celui d'une seule passe) ;
        // =0 passe par le même chemin sans jamais céder (résultat identique attendu).
        let yield_test = std::env::var("VOCSCRIPT_YIELD_TEST").ok().filter(|v| v == "0" || v == "1");
        let res = if let Some(mode) = yield_test {
            let mut yields = 0usize;
            let mut serve = || yields += 1;
            let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(mode == "1"));
            let r = pipeline::transcribe_file_yielding(
                &engine,
                cfg,
                &dict,
                f,
                &req,
                Some(progress),
                Some(pipeline::Yield { flag, serve: &mut serve }),
            );
            eprintln!("cession : {yields} reprise(s)");
            r
        } else {
            pipeline::transcribe_file(&engine, cfg, &dict, f, &req, Some(progress))
        };
        pb.finish_and_clear();
        let mut t = match res {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[{}/{}] ÉCHEC {} : {e:#}", i + 1, n, f.display());
                failures += 1;
                continue;
            }
        };
        let subject = if a.depot {
            // Compte rendu et sujet en un seul appel LLM quand c'est possible.
            let (s, notes) = text::topic::summarize_and_subject(
                &cfg.for_recordings(),
                &mut t,
                &dict,
                a.summary.as_deref().unwrap_or(""),
            );
            for n in notes {
                eprintln!("{n}");
            }
            if a.title.is_none() {
                t.title = s.title.clone();
            }
            Some(s)
        } else {
            if let Some(kind) = &a.summary {
                match text::llm::summarize(cfg, &t.text(), kind) {
                    Ok(s) => t.summary = Some(s),
                    Err(e) => eprintln!("synthèse impossible : {e:#}"),
                }
            }
            None
        };
        if let Some(st) = &store {
            t.id = Some(st.insert_transcript(&t)?);
        }
        if let Some(s) = &subject {
            // Début de l'enregistrement ≈ dernière modification du fichier moins sa durée.
            let started = std::fs::metadata(f)
                .and_then(|m| m.modified())
                .map(|m| chrono::DateTime::<chrono::Local>::from(m) - chrono::Duration::seconds(t.duration_s as i64))
                .unwrap_or_else(|_| chrono::Local::now());
            match depot::write(cfg, &t, s, &started, Some(f), Some(&out_dir)) {
                Ok(Some(p)) => println!("{}", p.display()),
                Ok(None) => eprintln!("dépôt désactivé ([recorder] depot vide)"),
                Err(e) => eprintln!("dépôt : {e:#}"),
            }
        }
        eprintln!(
            "[{}/{}] {} — {} en {:.1} s (×{:.1}), langue {}{}",
            i + 1,
            n,
            f.display(),
            asr::fmt_clock(t.duration_s),
            t.processing_s,
            t.duration_s / t.processing_s.max(0.001),
            t.language,
            t.id.map(|id| format!(", historique t{id}")).unwrap_or_default()
        );
        if let Some(fmt) = &a.stdout {
            let fmt = &export::parse_formats(std::slice::from_ref(fmt))?[0];
            print!("{}", export::render(&t, fmt, &eo)?);
        } else {
            for p in export::write_all(&t, &formats, &out_dir, &stem, &eo)? {
                println!("{}", p.display());
            }
        }
        for line in pipeline::send_webhooks(cfg, &t) {
            eprintln!("{line}");
        }
    }
    if failures > 0 {
        bail!("{failures} fichier(s) en échec");
    }
    Ok(())
}

fn cmd_models(cmd: ModelsCmd) -> Result<()> {
    match cmd {
        ModelsCmd::List => {
            let inst = asr::models::installed();
            println!("Catalogue :");
            for m in asr::models::CATALOG {
                let mark = if inst.iter().any(|i| i.name == m.name) { "*" } else { " " };
                println!("  {mark} {:<22} {:>6} Mo  {}", m.name, m.size_mb, m.desc);
            }
            let custom: Vec<_> = inst.iter().filter(|i| asr::models::find(&i.name).is_none()).collect();
            if !custom.is_empty() {
                println!("Personnalisés :");
                for i in custom {
                    println!("  * {:<22} {:>6} Mo  {}", i.name, i.size / 1_000_000, i.path.display());
                }
            }
            println!("Dossier : {}", config::models_dir().display());
            Ok(())
        }
        ModelsCmd::Download { name, force } if matches!(name.as_str(), "diarisation" | "diarization") => {
            diarize::download_models(force)?;
            println!("{}", config::models_dir().display());
            Ok(())
        }
        ModelsCmd::Download { name, force } => {
            let p = asr::models::download(&name, force)?;
            println!("{}", p.display());
            Ok(())
        }
        ModelsCmd::Remove { name } => {
            let p = asr::models::remove(&name)?;
            println!("supprimé : {}", p.display());
            Ok(())
        }
        ModelsCmd::Path => {
            println!("{}", config::models_dir().display());
            Ok(())
        }
    }
}

fn cmd_dict(cmd: DictCmd) -> Result<()> {
    let mut d = Dictionary::load()?;
    match cmd {
        DictCmd::List => {
            println!("Vocabulaire ({}) :", d.vocabulary.len());
            for t in &d.vocabulary {
                println!("  {t}");
            }
            println!("Remplacements ({}) :", d.replacements.len());
            for (k, v) in &d.replacements {
                println!("  {k} => {v}");
            }
            println!("Snippets ({}) :", d.snippets.len());
            for (k, v) in &d.snippets {
                println!("  {k} => {}", v.replace('\n', "\\n"));
            }
            println!("Fichier : {}", config::dictionary_path().display());
            return Ok(());
        }
        DictCmd::Add { terms } => {
            for t in terms {
                let t = t.trim().to_string();
                if !t.is_empty() && !d.vocabulary.contains(&t) {
                    d.vocabulary.push(t);
                }
            }
        }
        DictCmd::Replace { from, to } => {
            d.replacements.insert(from.to_lowercase(), to);
        }
        DictCmd::Snippet { trigger, text } => {
            d.snippets.insert(trigger.to_lowercase(), text.replace("\\n", "\n"));
        }
        DictCmd::Remove { key } => {
            let before = d.vocabulary.len() + d.replacements.len() + d.snippets.len();
            d.vocabulary.retain(|t| t != &key);
            d.replacements.remove(&key.to_lowercase());
            d.snippets.remove(&key.to_lowercase());
            if before == d.vocabulary.len() + d.replacements.len() + d.snippets.len() {
                bail!("« {key} » introuvable dans le dictionnaire");
            }
        }
        DictCmd::Import { file } => {
            let s = std::fs::read_to_string(&file)?;
            let mut n = 0;
            for line in s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                if let Some((a, b)) = line.split_once("=>") {
                    d.replacements.insert(a.trim().to_lowercase(), b.trim().to_string());
                } else if !d.vocabulary.contains(&line.to_string()) {
                    d.vocabulary.push(line.to_string());
                }
                n += 1;
            }
            eprintln!("{n} entrées importées");
        }
        DictCmd::Export => {
            for t in &d.vocabulary {
                println!("{t}");
            }
            for (k, v) in &d.replacements {
                println!("{k} => {v}");
            }
            return Ok(());
        }
    }
    d.save()?;
    eprintln!("dictionnaire enregistré : {}", config::dictionary_path().display());
    Ok(())
}

fn cmd_history(cfg: &Config, cmd: HistoryCmd) -> Result<()> {
    let st = store::Store::open()?;
    match cmd {
        HistoryCmd::Dictations { query, limit, json } => {
            let rows = st.dictations(query.as_deref(), limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                for d in rows {
                    println!(
                        "d{:<5} {}  {:<14} {:<8} {:>5} ms  {}",
                        d.id,
                        d.created_at,
                        truncate(&d.app, 14),
                        d.profile,
                        d.latency_ms,
                        d.final_text.replace('\n', " ⏎ ")
                    );
                }
            }
        }
        HistoryCmd::Transcripts { query, limit, json } => {
            let rows = st.transcripts(query.as_deref(), limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                for t in rows {
                    println!(
                        "t{:<5} {}  {:>8}  {:<30}  {}",
                        t.id,
                        t.created_at,
                        asr::fmt_clock(t.duration_s),
                        truncate(&t.title, 30),
                        t.snippet.replace('\n', " ")
                    );
                }
            }
        }
        HistoryCmd::Show { id, format } => {
            let t = st.transcript(id)?.with_context(|| format!("transcription t{id} introuvable"))?;
            let f = &export::parse_formats(&[format])?[0];
            print!("{}", export::render(&t, f, &export::ExportOptions::default())?);
        }
        HistoryCmd::Export { id, formats, output_dir } => {
            let t = st.transcript(id)?.with_context(|| format!("transcription t{id} introuvable"))?;
            let stem = sanitize(&t.title);
            for p in export::write_all(&t, &export::parse_formats(&formats)?, &output_dir, &stem, &Default::default())?
            {
                println!("{}", p.display());
            }
        }
        HistoryCmd::Redo { id, model, profile } => {
            let d = st.dictation(id)?.with_context(|| format!("dictée d{id} introuvable"))?;
            if d.audio_path.is_empty() || !Path::new(&d.audio_path).is_file() {
                bail!("aucun audio conservé pour d{id} (activez dictation.keep_audio)");
            }
            let engine = load_engine(cfg, model.as_deref())?;
            let dec = audio::decode::decode_file(Path::new(&d.audio_path), false)?;
            let dict = Dictionary::load()?;
            let profile = profile.unwrap_or_else(|| d.profile.clone());
            let (raw, lang) = dictate::transcribe_take(&engine, cfg, &dict, &dec.mono(), &profile)?;
            let p = text::process_dictation(cfg, &dict, &raw, &profile, &d.app, &lang);
            println!("avant : {}\naprès : {}", d.final_text, p.text);
        }
        HistoryCmd::Delete { key, files } => {
            let ok = if let Some(id) = key.strip_prefix('t') {
                let id: i64 = id.parse()?;
                if files {
                    let t = st.transcript(id)?;
                    let dir = t.as_ref().and_then(|t| Path::new(&t.source).parent().map(Path::to_path_buf));
                    let txt = depot::find_by_history(cfg, id);
                    let f = depot::forget(cfg, txt.as_deref(), dir.as_deref(), None)?;
                    for p in [&f.depot, &f.dir].into_iter().flatten() {
                        println!("supprimé : {}", depot::tilde(p));
                    }
                }
                st.delete_transcript(id)?
            } else if let Some(id) = key.strip_prefix('d') {
                st.delete_dictation(id.parse()?)?
            } else {
                bail!("préfixez l'identifiant par t (transcription) ou d (dictée)");
            };
            println!("{}", if ok { "supprimé" } else { "introuvable" });
        }
        HistoryCmd::Stats => {
            let s = st.stats()?;
            println!("Dictées        : {} ({} mots, {:.1} min d'audio)", s.dictations, s.words, s.audio_minutes);
            println!(
                "Latence        : p50 {:.0} ms, p95 {:.0} ms (fin de parole -> texte inséré)",
                s.latency_p50_ms, s.latency_p95_ms
            );
            println!("Transcriptions : {} ({:.2} h)", s.transcripts, s.transcribed_hours);
        }
        HistoryCmd::Purge => {
            let (r, a) = st.purge(&cfg.history)?;
            println!("{r} dictée(s) et {a} fichier(s) audio supprimés");
        }
    }
    Ok(())
}

/// `vocscript devices --test` : ce que la dictée reçoit réellement d'un micro.
fn mic_test(hint: &str, seconds: f64, save: Option<&Path>) -> Result<()> {
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let rec = audio::capture::Recorder::start(hint)?;
    let rate = rec.rate;
    println!(
        "\ntest de « {} » ({rate} Hz, ouvert en {} ms) pendant {seconds:.0} s — parlez normalement…",
        rec.device,
        t0.elapsed().as_millis()
    );
    let start = Instant::now();
    let mut all: Vec<f32> = Vec::new();
    let mut first_frames_ms = None;
    while start.elapsed().as_secs_f64() < seconds.max(0.5) {
        std::thread::sleep(Duration::from_millis(500));
        let chunk = rec.drain();
        if first_frames_ms.is_none() && !chunk.is_empty() {
            first_frames_ms = Some(start.elapsed().as_millis());
        }
        let s = audio::take_stats(&chunk, rate);
        println!(
            "  {:>5.1} s  {:>6} échantillons  crête {:.4}  RMS {:.4}",
            start.elapsed().as_secs_f64(),
            chunk.len(),
            s.peak,
            s.rms
        );
        all.extend(chunk);
    }
    let wall_ms = start.elapsed().as_millis() as u64;
    let device = rec.device.clone();
    drop(rec);
    let s = audio::take_stats(&all, rate);
    let s16 = audio::resample::resample(&all, rate, audio::SAMPLE_RATE);
    let voice = dictate::prepare_take(&s16).is_some();
    println!(
        "\nbilan : {} ms d'audio pour {wall_ms} ms d'horloge · 1ers échantillons à {} · 1er son à {} · crête {:.4} · RMS {:.4} · voix {} ms",
        s.audio_ms,
        first_frames_ms.map(|m| format!("{m} ms")).unwrap_or_else(|| "jamais".into()),
        s.first_sound_ms.map(|m| format!("{m} ms")).unwrap_or_else(|| "jamais".into()),
        s.peak,
        s.rms,
        s.voiced_ms
    );
    let verdict = if all.is_empty() {
        "AUCUN ÉCHANTILLON : le flux audio ne livre rien".to_string()
    } else if s.audio_ms * 2 < wall_ms {
        format!("AUDIO INCOMPLET : seulement {} ms reçus sur {wall_ms} ms", s.audio_ms)
    } else if s.peak < audio::DIGITAL_SILENCE {
        "SILENCE NUMÉRIQUE : que des zéros (micro coupé sur le casque, ou ce processus n'a pas la permission micro)"
            .to_string()
    } else if !voice {
        "SIGNAL SANS VOIX : du signal, mais trop faible pour la dictée".to_string()
    } else {
        "OK : de la voix est détectée, la dictée devrait fonctionner".to_string()
    };
    println!("verdict ({device}) : {verdict}");
    if let Some(p) = save {
        audio::write_wav(p, &[&s16], audio::SAMPLE_RATE)?;
        println!("prise enregistrée : {}", p.display());
    }
    Ok(())
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

pub fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || "-_ .".contains(c) { c } else { '_' }).collect();
    let t = t.trim().to_string();
    if t.is_empty() { "transcription".into() } else { t }
}

/// Transcription de l'historique et son audio (mono 16 kHz).
fn history_audio(target: &str) -> Result<(store::Store, asr::Transcript, Vec<f32>)> {
    let id: i64 = target.trim_start_matches('t').parse().context("attendu : t<ID> de l'historique")?;
    let st = store::Store::open()?;
    let t = st.transcript(id)?.with_context(|| format!("transcription t{id} introuvable"))?;
    let audio = Path::new(&t.source);
    if !audio.is_file() {
        bail!("t{id} : pas d'audio conservé ({}) — l'écoute continue ne garde pas l'audio", t.source);
    }
    let mono = audio::decode::decode_file(audio, false)?.mono();
    Ok((st, t, mono))
}

fn cmd_diarize(cfg: &Config, target: &str, speakers: Option<usize>, seuil: Option<f32>, dry_run: bool) -> Result<()> {
    let t0 = std::time::Instant::now();
    let mut d = diarize::Diarizer::load(cfg.threads())?;
    let is_history =
        target.starts_with('t') && target[1..].chars().all(|c| c.is_ascii_digit()) && !Path::new(target).exists();
    if !is_history {
        let mono = audio::decode::decode_file(Path::new(target), false)?.mono();
        let turns = d.turns(&mono, speakers, seuil)?;
        for tr in &turns {
            println!(
                "{} → {}  Voix {}  ({:.2} → {:.2})",
                asr::fmt_clock(tr.start),
                asr::fmt_clock(tr.end),
                tr.speaker + 1,
                tr.start,
                tr.end
            );
        }
        eprintln!("{} tour(s), {:.1} s de calcul", turns.len(), t0.elapsed().as_secs_f64());
        return Ok(());
    }
    let (st, mut t, mono) = history_audio(target)?;
    let old = t.segments.clone();
    let segs: Vec<asr::Segment> = t
        .segments
        .iter()
        .cloned()
        .map(|mut s| {
            s.speaker = None;
            s.speaker_manual = false;
            s
        })
        .collect();
    let (mut labeled, summary) = diarize::label(&mut d, &mono, segs, speakers, seuil)?;
    // corrections faites dans le hub et noms donnés aux voix : gardés
    diarize::carry_labels(&old, &mut labeled);
    t.segments = labeled;
    eprintln!("{summary} — {:.1} s de calcul pour {}", t0.elapsed().as_secs_f64(), asr::fmt_clock(t.duration_s));
    if dry_run {
        print!("{}", export::to_txt(&t, &export::ExportOptions { timestamps_in_txt: true, ..Default::default() }));
        return Ok(());
    }
    for p in depot::save_voices(cfg, &st, &t)? {
        println!("{}", depot::tilde(&p));
    }
    Ok(())
}

fn cmd_voix(cfg: &Config, cmd: VoixCmd) -> Result<()> {
    match cmd {
        VoixCmd::Statut => match diarize::load_moi() {
            Some(v) => println!(
                "empreinte « Moi » : {:.0} s de parole, mise à jour {} ({})",
                v.seconds,
                v.updated,
                diarize::moi_path().display()
            ),
            None => println!("aucune empreinte « Moi » (vocscript voix moi t<ID> \"Voix N\")"),
        },
        VoixCmd::Oublier => {
            let p = diarize::moi_path();
            if p.is_file() {
                std::fs::remove_file(&p)?;
                println!("supprimé : {}", p.display());
            } else {
                println!("aucune empreinte");
            }
        }
        VoixCmd::Moi { target, voix, remplacer } => {
            let d = diarize::Diarizer::load(cfg.threads())?;
            let sr = audio::SAMPLE_RATE as f64;
            let (pieces, mono): (Vec<(f64, f64)>, Vec<f32>) = if Path::new(&target).is_file() {
                let mono = audio::decode::decode_file(Path::new(&target), false)?.mono();
                (vec![(0.0, mono.len() as f64 / sr)], mono)
            } else {
                let voix = voix.context("précisez la voix : vocscript voix moi t<ID> \"Voix 2\"")?;
                let (_, t, mono) = history_audio(&target)?;
                let p: Vec<(f64, f64)> = t
                    .segments
                    .iter()
                    .filter(|s| s.speaker.as_deref() == Some(voix.as_str()) && s.end - s.start >= 1.5)
                    .map(|s| (s.start, s.end))
                    .collect();
                if p.is_empty() {
                    bail!("aucun segment de « {voix} » d'au moins 1,5 s dans {target} (diarisez-la d'abord)");
                }
                (p, mono)
            };
            // les plus longs passages d'abord, 3 min au plus
            let mut pieces = pieces;
            pieces.sort_by(|a, b| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
            let (mut acc, mut used) = (Vec::<f32>::new(), 0.0);
            for (a, b) in pieces {
                if used >= 180.0 {
                    break;
                }
                // tranches de 10 s au plus : l'empreinte d'un long fichier reste comparable
                let mut x = a;
                while x < b && used < 180.0 {
                    let y = (x + 10.0).min(b);
                    let (i, j) = ((x * sr) as usize, ((y * sr) as usize).min(mono.len()));
                    if y - x >= 1.5
                        && let Some(e) = d.embedding(&mono[i..j])
                    {
                        if acc.is_empty() {
                            acc = vec![0.0; e.len()];
                        }
                        acc.iter_mut().zip(&e).for_each(|(s, v)| *s += v * (y - x) as f32);
                        used += y - x;
                    }
                    x = y;
                }
            }
            if acc.is_empty() {
                bail!("pas assez de parole pour une empreinte");
            }
            let v = diarize::save_moi(&acc, used, remplacer)?;
            println!(
                "empreinte « Moi » {} : {:.0} s de parole ({})",
                if remplacer { "enregistrée" } else { "mise à jour" },
                v.seconds,
                diarize::moi_path().display()
            );
        }
    }
    Ok(())
}

fn cmd_summarize(cfg: &Config, target: &str, kind: &str, save: bool) -> Result<()> {
    let st = store::Store::open()?;
    let mut t: asr::Transcript = if let Ok(id) = target.trim_start_matches('t').parse::<i64>() {
        st.transcript(id)?.with_context(|| format!("transcription t{id} introuvable"))?
    } else {
        serde_json::from_str(&std::fs::read_to_string(target)?).context("JSON de transcription invalide")?
    };
    let s = text::llm::summarize(cfg, &t.text(), kind)?;
    println!("{s}");
    if save {
        t.summary = Some(s);
        if let Some(id) = t.id {
            st.update_transcript(&t)?;
            eprintln!("synthèse enregistrée dans t{id}");
        }
    }
    Ok(())
}

fn read_terms(p: Option<&Path>) -> Result<Vec<String>> {
    Ok(match p {
        Some(p) => std::fs::read_to_string(p)?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect(),
        None => vec![],
    })
}

fn cmd_wer(r: &Path, h: &Path, terms: Option<&Path>, diff: bool) -> Result<()> {
    let rt = std::fs::read_to_string(r)?;
    let ht = std::fs::read_to_string(h)?;
    let w = text::wer::wer(&rt, &ht);
    let c = text::wer::cer(&rt, &ht);
    println!(
        "WER {:.2} %  (S {} / D {} / I {} sur {} mots)",
        w.rate * 100.0,
        w.substitutions,
        w.deletions,
        w.insertions,
        w.reference_len
    );
    println!("CER {:.2} %", c.rate * 100.0);
    let terms = read_terms(terms)?;
    if !terms.is_empty() {
        let miss = text::wer::missing_terms(&rt, &ht, &terms);
        println!("Termes critiques manqués : {} / {}  {}", miss.len(), terms.len(), miss.join(", "));
    }
    if diff {
        for (op, a, b) in text::wer::diff(&rt, &ht) {
            match op {
                '=' => {}
                'S' => println!("  S  {a}  ->  {b}"),
                'D' => println!("  D  {a}"),
                _ => println!("  I        {b}"),
            }
        }
    }
    Ok(())
}

fn cmd_config(cfg: &Config, cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Init { force } => {
            let p = config::config_path();
            if p.exists() && !force {
                bail!("{} existe déjà (--force pour écraser)", p.display());
            }
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, config::DEFAULT_CONFIG_TOML)?;
            println!("{}", p.display());
        }
        ConfigCmd::Path => println!("{}", config::config_path().display()),
        ConfigCmd::Show => println!("{}", toml::to_string_pretty(cfg)?),
    }
    Ok(())
}

fn cmd_doctor(cfg: &Config) -> Result<()> {
    let ok = |b: bool| if b { "OK " } else { "-- " };
    println!("Dossier            : {}", config::base_dir().display());
    println!(
        "Configuration      : {}{}",
        config::config_path().display(),
        if config::config_path().exists() { "" } else { " (absente : valeurs par défaut)" }
    );
    match asr::models::resolve(&cfg.general.model) {
        Ok(p) => println!("{}Modèle            : {}", ok(true), p.display()),
        Err(e) => println!("{}Modèle            : {e}", ok(false)),
    }
    println!(
        "{}VAD Silero        : {}",
        ok(asr::models::vad_model_path().is_some()),
        asr::models::vad_model_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("absent (vocscript models download {})", asr::models::VAD_MODEL))
    );
    match audio::capture::list_input_devices() {
        Ok(v) => {
            let d = v.iter().find(|d| d.is_default).map(|d| d.name.clone()).unwrap_or_else(|| "aucun".into());
            println!("{}Micro par défaut  : {d} ({} périphérique(s))", ok(!v.is_empty()), v.len());
            if let Some(l) = v.iter().find(|d| {
                let n = d.name.to_lowercase();
                n.contains("blackhole") || n.contains("loopback") || n.contains("soundflower")
            }) {
                println!("{}Audio système     : {} (utilisable avec `record --system`)", ok(true), l.name);
            } else {
                println!(
                    "{}Audio système     : aucun périphérique de bouclage (BlackHole) — `record --system` indisponible",
                    ok(false)
                );
            }
        }
        Err(e) => println!("{}Micro             : {e}", ok(false)),
    }
    println!(
        "{}Accessibilité     : {}",
        ok(dictate::accessibility_trusted()),
        if dictate::accessibility_trusted() {
            "autorisée (collage au curseur possible)"
        } else {
            "NON autorisée pour ce terminal/app : Réglages > Confidentialité > Accessibilité"
        }
    );
    match dictate::keytap::TriggerKey::parse(&cfg.dictation.trigger_key) {
        Ok(Some(t)) => {
            let listen = dictate::keytap::listen_access() || dictate::accessibility_trusted();
            println!(
                "{}Touche {:<10} : {}",
                ok(listen),
                t.label,
                if listen {
                    "écoute du clavier autorisée (maintenir = dicter, double appui = mains libres)"
                } else {
                    "écoute du clavier NON autorisée : Réglages > Confidentialité > Accessibilité"
                }
            );
            if t.keycode == 63 {
                let usage = dictate::keytap::globe_key_usage();
                println!(
                    "{}Touche Fn (globe)  : « {} »{}",
                    ok(usage == Some(0)),
                    dictate::keytap::globe_usage_label(usage),
                    if usage == Some(0) {
                        ""
                    } else {
                        " → Réglages > Clavier > « Appuyer sur la touche Globe pour » : Ne rien faire"
                    }
                );
            }
            let willow = std::process::Command::new("pgrep")
                .args(["-f", "Willow Voice.app"])
                .output()
                .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());
            if willow {
                println!("{}Willow Voice      : ouvert — il utilise aussi Fn, quittez-le", ok(false));
            }
        }
        Ok(None) => println!("   Touche seule      : désactivée (trigger_key = \"\")"),
        Err(e) => println!("{}Touche seule      : {e}", ok(false)),
    }
    println!(
        "{}ffmpeg            : {}",
        ok(audio::decode::ffmpeg_available()),
        if audio::decode::ffmpeg_available() {
            "présent (formats étendus)"
        } else {
            "absent (Opus/WebM indisponibles)"
        }
    );
    let ytdlp = std::process::Command::new("yt-dlp").arg("--version").output().is_ok();
    println!("{}yt-dlp            : {}", ok(ytdlp), if ytdlp { "présent (transcription d'URL)" } else { "absent" });
    println!(
        "{}Mode local strict : {}",
        ok(cfg.general.local_only),
        if cfg.general.local_only { "actif" } else { "INACTIF : LLM/webhooks distants autorisés" }
    );
    if cfg.llm.enabled {
        match text::llm::LlmClient::from_config(cfg).and_then(|c| c.ping()) {
            Ok(models) => println!(
                "{}LLM               : {} ({} modèle(s) ; « {} » {})",
                ok(true),
                cfg.llm.base_url,
                models.len(),
                cfg.llm.model,
                if models.iter().any(|m| m == &cfg.llm.model) { "disponible" } else { "NON listé" }
            ),
            Err(e) => println!("{}LLM               : {} injoignable : {e:#}", ok(false), cfg.llm.base_url),
        }
    } else {
        println!("--  LLM               : désactivé ([llm] enabled = false) — profils brut/anglais uniquement");
    }
    let dict = Dictionary::load()?;
    println!(
        "    Dictionnaire      : {} termes, {} remplacements, {} snippets",
        dict.vocabulary.len(),
        dict.replacements.len(),
        dict.snippets.len()
    );
    println!("    whisper.cpp       : {}", whisper_rs::WHISPER_CPP_VERSION);
    Ok(())
}
