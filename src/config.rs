//! Configuration (TOML) et chemins de l'application.
//!
//! - `config.toml`     : réglages édités à la main (jamais réécrit par l'application).
//! - `dictionary.toml` : vocabulaire, remplacements et snippets (géré par `vocscript dict`).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn base_dir() -> PathBuf {
    if let Ok(d) = std::env::var("VOCSCRIPT_HOME") {
        return PathBuf::from(d);
    }
    directories::ProjectDirs::from("", "", "vocscript")
        .map(|p| p.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".vocscript"))
}

pub fn models_dir() -> PathBuf {
    base_dir().join("models")
}
pub fn audio_dir() -> PathBuf {
    base_dir().join("audio")
}
pub fn config_path() -> PathBuf {
    base_dir().join("config.toml")
}
pub fn dictionary_path() -> PathBuf {
    base_dir().join("dictionary.toml")
}
pub fn db_path() -> PathBuf {
    base_dir().join("history.sqlite")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub dictation: Dictation,
    pub cleanup: Cleanup,
    pub llm: Llm,
    pub profiles: BTreeMap<String, Profile>,
    pub app_rules: Vec<AppRule>,
    pub transcribe: TranscribeCfg,
    pub watch: Vec<WatchCfg>,
    pub webhooks: Vec<Webhook>,
    pub server: Server,
    pub history: History,
    pub recorder: RecorderCfg,
    pub listen: ListenCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Langue par défaut : "auto", "fr", "en", ...
    pub language: String,
    /// Nom d'un modèle du catalogue (`vocscript models list`) ou chemin vers un fichier ggml.
    pub model: String,
    /// Modèle plus léger pour la dictée (vide = même modèle que `model`).
    pub dictation_model: String,
    /// 0 = automatique.
    pub threads: usize,
    pub use_gpu: bool,
    /// Mode strictement local : refuse tout hôte réseau non local (LLM, webhooks, URL).
    pub local_only: bool,
    /// Recherche automatique des mises à jour, une fois par jour : une requête à l'API GitHub, qui
    /// ne reçoit que la version de l'app. Indépendante de `local_only` (voir `update`).
    pub check_updates: bool,
    /// Détection d'activité vocale (Silero VAD) avant Whisper.
    pub vad: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            language: "fr".into(),
            model: "large-v3-turbo-q5_0".into(),
            dictation_model: String::new(),
            threads: 0,
            use_gpu: true,
            local_only: true,
            check_updates: true,
            vad: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Dictation {
    /// Touche seule façon Willow Voice : maintenir = push-to-talk, double appui = mains libres
    /// (un appui arrête). "fn", "right_option", "right_command", "right_control", "right_shift" ou "".
    pub trigger_key: String,
    /// Délai maximal entre les deux appuis du double appui (ms).
    pub double_tap_ms: u64,
    /// Mode Enregistrement façon ChatGPT : "fn+space" (touche de déclenchement + Espace),
    /// un raccourci classique ("ctrl+alt+r") ou "" pour désactiver. Voir [recorder].
    pub record_hotkey: String,
    /// Bulle d'état en bas de l'écran pendant la dictée.
    pub overlay: bool,
    /// Raccourci clavier classique (maintenir = push-to-talk, appui bref = mains libres) ; "" = aucun.
    pub hotkey: String,
    /// Raccourci « commande » : applique une instruction vocale au texte sélectionné (LLM).
    pub command_hotkey: String,
    /// "auto" (maintenir ou appui bref), "hold" (maintenir uniquement), "toggle" (appui/appui).
    pub mode: String,
    /// "paste" (presse-papiers + Cmd+V), "type" (frappe simulée), "clipboard" (copie seule).
    pub insert: String,
    pub restore_clipboard: bool,
    pub sounds: bool,
    /// Profil par défaut (voir [profiles]).
    pub profile: String,
    pub min_duration_ms: u64,
    pub max_duration_s: u64,
    /// Conserver l'audio de chaque dictée (rejouable / re-transcriptible).
    pub keep_audio: bool,
    /// Garder le micro ouvert entre deux dictées (latence plus faible, voyant micro allumé).
    pub keep_mic_open: bool,
    /// Nom (ou fragment) du périphérique d'entrée ; vide = périphérique par défaut.
    pub input_device: String,
    /// Ajoute un espace avant le texte inséré lorsque la dictée précédente date de moins de N s.
    pub smart_spacing_s: u64,
    /// Apprend les corrections faites dans le champ après une dictée (« kubernetis » -> « Kubernetes ») :
    /// le champ est relu par l'API Accessibilité pendant `learn_seconds`, en mémoire seulement.
    pub learn_corrections: bool,
    pub learn_seconds: u64,
    /// Encodeur Whisper limité à la durée de la prise (latence ÷2 à ÷3, à valider avec `bench`).
    pub fast_encoder: bool,
    /// Un appui isolé sur la touche (ni maintien ni double appui) affiche brièvement un rappel :
    /// on voit que la touche a été reçue, au lieu de ne rien voir du tout.
    pub tap_hint: bool,
}

impl Default for Dictation {
    fn default() -> Self {
        Self {
            trigger_key: "fn".into(),
            double_tap_ms: 350,
            record_hotkey: "fn+space".into(),
            overlay: true,
            hotkey: String::new(),
            command_hotkey: "alt+shift+space".into(),
            mode: "auto".into(),
            insert: "paste".into(),
            restore_clipboard: true,
            sounds: true,
            profile: "brut".into(),
            min_duration_ms: 350,
            max_duration_s: 600,
            keep_audio: false,
            keep_mic_open: false,
            input_device: String::new(),
            smart_spacing_s: 30,
            learn_corrections: true,
            learn_seconds: 90,
            fast_encoder: true,
            tap_hint: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Cleanup {
    /// Supprime « euh », « hum », « um »...
    pub remove_fillers: bool,
    pub extra_fillers: Vec<String>,
    /// « nouvelle ligne », « nouveau paragraphe », « puce », « efface ça »...
    pub voice_commands: bool,
    /// « virgule », « point d'interrogation »... (désactivé : Whisper ponctue déjà).
    pub spoken_punctuation: bool,
    /// Correction approximative des termes du vocabulaire (« blood hound » -> « BloodHound »).
    pub fuzzy_vocabulary: bool,
    pub fuzzy_threshold: f64,
}

impl Default for Cleanup {
    fn default() -> Self {
        Self {
            remove_fillers: true,
            extra_fillers: vec![],
            voice_commands: true,
            spoken_punctuation: false,
            fuzzy_vocabulary: true,
            fuzzy_threshold: 0.88,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Llm {
    /// Active le post-traitement LLM pour les profils qui le demandent.
    pub enabled: bool,
    /// Endpoint compatible OpenAI (Ollama : http://127.0.0.1:11434/v1, LM Studio : http://127.0.0.1:1234/v1).
    pub base_url: String,
    pub model: String,
    /// Variable d'environnement contenant la clé API (BYOK), si nécessaire.
    pub api_key_env: String,
    pub timeout_s: u64,
    pub temperature: f32,
}

impl Default for Llm {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: "http://127.0.0.1:11434/v1".into(),
            model: "qwen2.5:7b-instruct".into(),
            api_key_env: "VOCSCRIPT_LLM_API_KEY".into(),
            timeout_s: 30,
            temperature: 0.2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Profile {
    pub description: String,
    /// Passe le texte au LLM avec `prompt` (sinon : nettoyage déterministe seulement).
    pub llm: bool,
    pub prompt: String,
    /// Langue forcée pour ce profil (vide = langue générale).
    pub language: String,
    /// Traduction Whisper vers l'anglais.
    pub translate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppRule {
    /// Identifiant de bundle (com.tinyspeck.slackmacgap) ou fragment du nom de l'app ("Slack").
    pub app: String,
    pub profile: String,
    /// Surcharge du mode d'insertion pour cette app.
    pub insert: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscribeCfg {
    pub formats: Vec<String>,
    /// Dossier de sortie par défaut (vide = à côté du fichier source).
    pub output_dir: String,
    /// Longueur maximale d'un sous-titre en caractères (0 = segments Whisper).
    pub max_chars: usize,
    /// Marque les pauses plus longues que N secondes (0 = désactivé).
    pub pause_marker_s: f64,
    /// Noms des voix pour les enregistrements stéréo (canal gauche, canal droit).
    pub channel_speakers: Vec<String>,
    /// Diarisation des enregistrements à une seule source (micro seul, téléphone) : « Voix 1 »,
    /// « Voix 2 »… ou « Moi » une fois la voix apprise (`vocscript voix moi`). Sans effet tant que
    /// les modèles ne sont pas installés (`vocscript models download diarisation`).
    pub diarize: bool,
}

impl Default for TranscribeCfg {
    fn default() -> Self {
        Self {
            formats: vec!["txt".into(), "srt".into(), "json".into()],
            output_dir: String::new(),
            max_chars: 0,
            pause_marker_s: 0.0,
            channel_speakers: vec!["Moi".into(), "Interlocuteur".into()],
            diarize: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WatchCfg {
    pub dir: String,
    pub output_dir: String,
    pub formats: Vec<String>,
    /// "keep", "move" ou "delete".
    pub after: String,
    pub move_to: String,
    pub recursive: bool,
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Webhook {
    pub url: String,
    /// "json" ou "markdown".
    pub format: String,
    /// En-tête d'authentification complet, ex. "Authorization: Bearer xxx".
    pub header: String,
    pub method: String,
    pub retries: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    pub bind: String,
    /// Jeton Bearer de l'API complète, exigé si non vide.
    pub token: String,
    /// Décharge le modèle Whisper après N secondes sans transcription (0 = toujours chargé).
    pub idle_unload_s: u64,
}

impl Default for Server {
    fn default() -> Self {
        Self { bind: "127.0.0.1:8177".into(), token: String::new(), idle_unload_s: 300 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub enabled: bool,
    /// Suppression automatique des dictées plus anciennes (0 = jamais).
    pub retention_days: u32,
    /// Suppression automatique des fichiers audio conservés (0 = jamais).
    pub audio_retention_days: u32,
}

impl Default for History {
    fn default() -> Self {
        Self { enabled: true, retention_days: 0, audio_retention_days: 7 }
    }
}

pub fn default_profiles() -> BTreeMap<String, Profile> {
    let mut m = BTreeMap::new();
    let p = |d: &str, llm: bool, prompt: &str| Profile {
        description: d.into(),
        llm,
        prompt: prompt.into(),
        ..Default::default()
    };
    m.insert(
        "brut".into(),
        p(
            "Transcription fidèle, nettoyage déterministe uniquement (hésitations, commandes vocales, dictionnaire).",
            false,
            "",
        ),
    );
    m.insert(
        "propre".into(),
        p(
            "Texte nettoyé par LLM : ponctuation, hésitations, auto-corrections orales (« mardi, non jeudi »).",
            true,
            "Corrige la transcription : ponctuation, majuscules, accords, suppression des hésitations, répétitions et faux départs. \
Applique les auto-corrections orales (« mardi, non jeudi » devient « jeudi »). Conserve le vocabulaire, le ton et le sens exacts. \
N'ajoute aucune information.",
        ),
    );
    m.insert(
        "email".into(),
        p(
            "Mise en forme d'un email professionnel.",
            true,
            "Transforme la dictée en email professionnel bien structuré (salutation, paragraphes courts, formule de politesse) \
dans la langue de la dictée. Ne rajoute pas de faits absents de la dictée.",
        ),
    );
    m.insert(
        "message".into(),
        p(
            "Message court et naturel (Slack, Teams, SMS).",
            true,
            "Réécris la dictée en message instantané concis et naturel, sans formule de politesse superflue. Garde le sens exact.",
        ),
    );
    m.insert(
        "prompt".into(),
        p(
            "Prompt clair pour un agent de code (Claude Code, Codex...).",
            true,
            "Reformule la dictée en instruction claire et structurée pour un agent de développement. Conserve à l'identique \
les noms de fichiers, fonctions, variables, commandes, chemins, URL, IP et termes techniques. Utilise des listes si utile.",
        ),
    );
    m.insert(
        "notes".into(),
        p(
            "Notes structurées en liste à puces.",
            true,
            "Transforme la dictée en notes concises sous forme de liste à puces Markdown, regroupées par thème.",
        ),
    );
    m.insert(
        "anglais".into(),
        Profile {
            description: "Dictée dans n'importe quelle langue, texte inséré en anglais (traduction Whisper locale)."
                .into(),
            translate: true,
            ..Default::default()
        },
    );
    m
}

impl Config {
    /// Configuration à utiliser pour les enregistrements (réunions, fichiers).
    pub fn for_recordings(&self) -> std::borrow::Cow<'_, Config> {
        std::borrow::Cow::Borrowed(self)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: General::default(),
            dictation: Dictation::default(),
            cleanup: Cleanup::default(),
            llm: Llm::default(),
            profiles: default_profiles(),
            app_rules: vec![],
            transcribe: TranscribeCfg::default(),
            watch: vec![],
            webhooks: vec![],
            server: Server::default(),
            history: History::default(),
            recorder: RecorderCfg::default(),
            listen: ListenCfg::default(),
        }
    }
}

/// Mode Enregistrement (façon bouton d'enregistrement de ChatGPT) : réunion ou note vocale, transcription
/// en direct dans un panneau flottant, puis transcription complète et compte rendu.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RecorderCfg {
    /// Dossier des enregistrements (audio + exports) ; vide = ~/Documents/vocscript.
    pub dir: String,
    /// Audio système enregistré en plus du micro (ex. "BlackHole") ; vide = micro seul.
    pub system_audio: String,
    /// Compte rendu LLM en fin d'enregistrement ("resume", "actions", "chapitres"…) ; "" = aucun.
    pub summary: String,
    /// Transcription en direct dans le panneau.
    pub live: bool,
    pub max_minutes: u64,
    /// Pastille compacte (chrono, pause, arrêt) au lieu du panneau complet ; un clic l'agrandit.
    pub discreet: bool,
    /// Panneau absent des partages d'écran et des captures (NSWindowSharingNone).
    pub hide_from_capture: bool,
    /// Dépôt : chaque enregistrement y dépose sa transcription complète en .txt nommé
    /// `AAAA-MM-JJ_HHhMM_sujet.txt` ; vide = désactivé.
    pub depot: String,
}

impl Default for RecorderCfg {
    fn default() -> Self {
        Self {
            dir: String::new(),
            system_audio: String::new(),
            summary: "resume".into(),
            live: true,
            max_minutes: 240,
            discreet: true,
            hide_from_capture: true,
            depot: "~/Documents/vocscript/Depot".into(),
        }
    }
}

/// Écoute continue : le micro reste ouvert, chaque conversation est transcrite et déposée dans
/// le dépôt ; l'audio n'est jamais écrit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ListenCfg {
    /// Écoute active au lancement du démon (ensuite, le menu de la barre d'état décide).
    pub enabled: bool,
    /// Micro ; vide = micro intégré du Mac s'il existe (un casque Bluetooth passerait en mode appel).
    pub input_device: String,
    /// Vide = transcription sur ce Mac.
    pub remote: String,
    /// Silence qui clôt une conversation (minutes).
    pub gap_minutes: f64,
    /// Durée maximale d'une conversation (minutes) : au-delà, un nouveau fichier commence.
    pub max_minutes: u64,
    /// Conversation de moins de N mots (télé, bribes) : pas de dépôt.
    pub min_words: usize,
    /// Compte rendu LLM de chaque conversation ("resume", "actions"… ; "" = aucun).
    pub summary: String,
}

impl Default for ListenCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            input_device: String::new(),
            remote: String::new(),
            gap_minutes: 3.0,
            max_minutes: 60,
            min_words: 8,
            summary: "resume".into(),
        }
    }
}

impl RecorderCfg {
    pub fn dir(&self) -> PathBuf {
        if self.dir.trim().is_empty() {
            directories::UserDirs::new()
                .and_then(|u| u.document_dir().map(|d| d.join("vocscript")))
                .unwrap_or_else(|| base_dir().join("enregistrements"))
        } else {
            expand_tilde(&self.dir)
        }
    }

    pub fn depot_dir(&self) -> Option<PathBuf> {
        let d = self.depot.trim();
        (!d.is_empty()).then(|| expand_tilde(d))
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let s = std::fs::read_to_string(path).with_context(|| format!("lecture de {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&s).with_context(|| format!("config invalide : {}", path.display()))?;
        // Les profils intégrés restent disponibles même si l'utilisateur n'en définit que quelques-uns.
        for (k, v) in default_profiles() {
            cfg.profiles.entry(k).or_insert(v);
        }
        Ok(cfg)
    }

    pub fn profile(&self, name: &str) -> Profile {
        self.profiles.get(name).cloned().unwrap_or_default()
    }

    /// Règle applicable à l'application active (bundle id exact ou fragment du nom).
    pub fn rule_for_app(&self, bundle_id: &str, app_name: &str) -> Option<&AppRule> {
        let b = bundle_id.to_lowercase();
        let n = app_name.to_lowercase();
        self.app_rules.iter().find(|r| {
            let a = r.app.to_lowercase();
            !a.is_empty() && (a == b || (!n.is_empty() && n.contains(&a)) || (!b.is_empty() && b.contains(&a)))
        })
    }

    pub fn threads(&self) -> usize {
        if self.general.threads > 0 {
            return self.general.threads;
        }
        std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4)
    }

    pub fn language_opt(lang: &str) -> Option<String> {
        let l = lang.trim().to_lowercase();
        if l.is_empty() || l == "auto" { None } else { Some(l) }
    }
}

/// Configuration commentée écrite par `vocscript config init`.
/// Identifiant de l'app (bundle) et de son agent de connexion.
pub const BUNDLE_ID: &str = "dev.vocscript.app";

pub const DEFAULT_CONFIG_TOML: &str = concat!(
    r#"# vocscript — configuration
# Chemin : ~/Library/Application Support/vocscript/config.toml (ou $VOCSCRIPT_HOME/config.toml)
# Toutes les clés sont optionnelles : les valeurs ci-dessous sont les valeurs par défaut.

[general]
language = "fr"                  # "auto" pour la détection automatique
model = "large-v3-turbo-q5_0"    # `vocscript models list` ; ou chemin vers un fichier ggml
dictation_model = ""             # modèle plus léger pour la dictée (vide = même modèle)
threads = 0                      # 0 = automatique
use_gpu = true                   # Metal sur Apple Silicon
local_only = true                # refuse tout hôte non local (LLM, webhooks, URL)
check_updates = true             # nouvelle version ? une requête par jour à GitHub (version de l'app seulement)
vad = true                       # Silero VAD : ignore les silences, limite les hallucinations

[dictation]
trigger_key = "fn"               # Fn maintenue = dictée ; double appui = mains libres (Fn pour arrêter)
                                 # autres choix : "right_option", "right_command", "right_control", "right_shift", ""
double_tap_ms = 350
record_hotkey = "fn+space"       # mode Enregistrement façon ChatGPT (ou "ctrl+alt+r", "" = désactivé)
overlay = true                   # bulle d'état en bas de l'écran pendant la dictée
hotkey = ""                      # raccourci classique (ex. "alt+space") : maintenir = push-to-talk ; appui bref = mains libres ; "" = aucun
command_hotkey = "alt+shift+space"  # instruction vocale appliquée au texte sélectionné (LLM requis)
mode = "auto"                    # "auto" | "hold" | "toggle"
insert = "paste"                 # "paste" | "type" | "clipboard"
restore_clipboard = true
sounds = true
profile = "brut"                 # profil par défaut, voir [profiles.*]
min_duration_ms = 350
max_duration_s = 600             # durée maximale d'une dictée (s) : bulle orange et jauge jusqu'à 2 min avant, rouge 30 s avant, puis arrêt et transcription
keep_audio = false               # conserver l'audio des dictées (purgé après history.audio_retention_days)
keep_mic_open = false
input_device = ""                # fragment du nom du micro ; vide = défaut système
smart_spacing_s = 30
learn_corrections = true         # un mot corrigé dans le champ après la dictée est appris (dictionnaire)
learn_seconds = 90               # durée de surveillance du champ après chaque dictée
fast_encoder = true              # encodeur réduit à la durée de la prise : latence ÷2-3 (comparez avec `bench --full-encoder`)
tap_hint = true                  # appui isolé sur la touche : bref rappel à l'écran (la touche a bien été reçue)

[cleanup]
remove_fillers = true
extra_fillers = []
voice_commands = true            # « nouvelle ligne », « nouveau paragraphe », « puce », « efface ça »
spoken_punctuation = false       # « virgule », « point d'interrogation »...
fuzzy_vocabulary = true
fuzzy_threshold = 0.88

[llm]
enabled = false
base_url = "http://127.0.0.1:11434/v1"   # Ollama ; LM Studio : http://127.0.0.1:1234/v1
model = "qwen2.5:7b-instruct"
api_key_env = "VOCSCRIPT_LLM_API_KEY"
timeout_s = 30
temperature = 0.2
"#,
    r#"
# Profils intégrés : brut, propre, email, message, prompt, notes, anglais.
# Exemple de profil personnalisé :
# [profiles.ticket]
# description = "Ticket Jira"
# llm = true
# prompt = "Rédige un ticket avec Contexte, Étapes de reproduction, Résultat attendu."

# Règles par application (bundle id ou fragment du nom) :
# [[app_rules]]
# app = "Slack"
# profile = "message"
#
# [[app_rules]]
# app = "com.microsoft.VSCode"
# profile = "brut"
# insert = "paste"

[transcribe]
formats = ["txt", "srt", "json"]   # txt srt vtt json md html csv docx
output_dir = ""
max_chars = 0                      # longueur max d'un sous-titre (0 = segments Whisper)
pause_marker_s = 0.0               # marque les pauses > N s
channel_speakers = ["Moi", "Interlocuteur"]
# Qui parle ? avec un seul micro (réunion en salle, téléphone) : « Voix 1 », « Voix 2 »… ou « Moi »
# une fois ta voix apprise (vocscript voix moi t<ID> "Voix N"). Modèles : vocscript models download diarisation
diarize = true

# Dossiers surveillés (`vocscript watch`) :
# [[watch]]
# dir = "~/Enregistrements/a-transcrire"
# output_dir = "~/Enregistrements/transcriptions"
# formats = ["md", "srt"]
# after = "move"                   # keep | move | delete
# move_to = "~/Enregistrements/traites"

# Webhooks appelés après chaque transcription de fichier :
# [[webhooks]]
# url = "http://127.0.0.1:5678/webhook/vocscript"
# format = "json"                  # json | markdown
# header = "Authorization: Bearer xxx"
# retries = 3

[server]
bind = "127.0.0.1:8177"
token = ""                         # jeton Bearer de l'API complète, exigé si non vide
"#,
    r#"idle_unload_s = 300                # décharge le modèle après 5 min sans transcription (0 = jamais)

[recorder]                       # mode Enregistrement (Fn+Espace) : réunion, note vocale
dir = ""                         # vide = ~/Documents/vocscript
system_audio = ""                # ex. "BlackHole" pour enregistrer aussi l'audio de la visio
summary = "resume"               # compte rendu LLM à la fin ("resume", "actions", "chapitres", "" = aucun)
live = true                      # transcription en direct dans le panneau
max_minutes = 240
discreet = true                  # pastille compacte en haut à droite ; clic sur ⤢ pour le panneau complet
hide_from_capture = true         # invisible dans les partages d'écran et captures
depot = "~/Documents/vocscript/Depot"   # transcript .txt complet « AAAA-MM-JJ_HHhMM_sujet.txt » ; "" = désactivé

[listen]                         # écoute continue (menu de la barre d'état › Écoute continue)
enabled = false                  # active au lancement du démon
input_device = ""                # vide = micro intégré du Mac (évite le mode appel des AirPods)
"#,
    r#"gap_minutes = 3.0                # silence qui clôt une conversation
max_minutes = 60                 # au-delà, un nouveau fichier commence
min_words = 8                    # en dessous, rien n'est déposé (télé, bribes)
summary = "resume"               # compte rendu LLM de chaque conversation ("" = aucun)

[history]
enabled = true
retention_days = 0                 # 0 = conserver
audio_retention_days = 7
"#,
);

// ---------------------------------------------------------------------------
// Dictionnaire personnel
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Dictionary {
    /// Termes à reconnaître (noms propres, acronymes, jargon) : injectés dans le prompt Whisper
    /// et utilisés pour la correction approximative.
    pub vocabulary: Vec<String>,
    /// Remplacements exacts (insensibles à la casse) : "kerbe roasting" = "Kerberoasting".
    pub replacements: BTreeMap<String, String>,
    /// Snippets : phrase déclencheuse -> texte inséré ("ma signature" = "Cordialement,\nM.").
    pub snippets: BTreeMap<String, String>,
}

impl Dictionary {
    pub fn load() -> Result<Self> {
        let p = dictionary_path();
        if !p.exists() {
            return Ok(Self::default());
        }
        let s = std::fs::read_to_string(&p)?;
        toml::from_str(&s).with_context(|| format!("dictionnaire invalide : {}", p.display()))
    }

    pub fn save(&self) -> Result<()> {
        let p = dictionary_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let s = toml::to_string_pretty(self)?;
        std::fs::write(&p, format!("# Dictionnaire vocscript (géré par `vocscript dict`, éditable à la main)\n\n{s}"))?;
        Ok(())
    }
}

/// Développe `~` en début de chemin.
pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(h) = std::env::var_os("HOME")
    {
        return PathBuf::from(h).join(rest);
    }
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_template_parses() {
        let c: super::Config = toml::from_str(super::DEFAULT_CONFIG_TOML).unwrap();
        assert_eq!(c.server.bind, "127.0.0.1:8177");
        assert_eq!(c.listen.gap_minutes, 3.0);
        assert!(c.history.enabled);
    }
}
