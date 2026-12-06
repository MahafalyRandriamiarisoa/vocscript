//! Sujet principal d'une transcription (titre court + mots-clés), pour nommer les fichiers du
//! dépotoir. Avec un LLM actif, le titre est rédigé par le
//! modèle, si possible dans le même appel que le compte rendu ; sinon il est tiré des
//! mots les plus caractéristiques : fréquence, termes du dictionnaire personnel, sigles,
//! expressions de deux mots qui reviennent, hors mots vides du français et de l'anglais.

use super::llm;
use crate::asr::Transcript;
use crate::config::{Config, Dictionary};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Default)]
pub struct Subject {
    /// Titre lisible (« Kerberoasting, Active Directory, audit »).
    pub title: String,
    /// Mots-clés, du plus au moins caractéristique (forme la plus fréquente dans le texte).
    pub keywords: Vec<String>,
    /// LLM qui a rédigé le titre et le compte rendu (« nvidia · deepseek-… ») ; None = mots-clés.
    pub llm: Option<String>,
    /// Provenance de l'enregistrement (« téléphone · <modèle> ») ; None = ce Mac.
    pub source: Option<String>,
}

const LLM_PROMPT: &str = "Donne le sujet principal de cette transcription en 3 à 7 mots, \
comme un nom de dossier : précis, sans guillemets, sans date, sans point final. \
Réponds uniquement par le sujet.";

/// Compte rendu (`kind` : "resume", "actions"… ; vide = aucun) puis sujet, en un seul appel LLM
/// quand c'est possible. Remplit `t.summary` ; renvoie le sujet et les remarques (échecs, replis).
pub fn summarize_and_subject(
    cfg: &Config,
    t: &mut Transcript,
    dict: &Dictionary,
    kind: &str,
) -> (Subject, Vec<String>) {
    let mut notes = Vec::new();
    let text = t.text();
    let mut use_llm = true;
    if !kind.trim().is_empty() && !text.trim().is_empty() {
        if llm::long_tasks_available(cfg) {
            match llm::summarize_with_subject(cfg, &text, kind.trim()) {
                Ok(s) => {
                    t.summary = Some(s.text).filter(|x| !x.trim().is_empty());
                    if let Some(title) = s.subject.as_deref().and_then(clean_llm_title) {
                        let keywords = keywords(&text, dict, 5);
                        return (Subject { title, keywords, llm: Some(s.llm), source: None }, notes);
                    }
                }
                Err(e) => {
                    // Inutile de refaire attendre un LLM qui vient d'échouer (2 × 10 min en gratuit).
                    notes.push(format!("compte rendu impossible : {e:#}"));
                    use_llm = false;
                }
            }
        } else {
            notes.push(format!("compte rendu : activez un LLM ({})", llm::HOW_TO_ENABLE));
        }
    }
    let (s, why) = subject_with(cfg, t, dict, use_llm);
    notes.extend(why);
    (s, notes)
}

/// Sujet d'une transcription ; renvoie aussi la raison d'un repli si le LLM a échoué.
fn subject_with(cfg: &Config, t: &Transcript, dict: &Dictionary, use_llm: bool) -> (Subject, Option<String>) {
    let text = t.text();
    let keywords = keywords(&text, dict, 5);
    let fallback = || Subject { title: title_from(&keywords), keywords: keywords.clone(), llm: None, source: None };
    if !use_llm || !llm::long_tasks_available(cfg) || text.trim().is_empty() {
        return (fallback(), None);
    }
    // Le compte rendu, s'il existe, est plus court et déjà synthétique.
    let source = t.summary.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&text);
    match llm::summary_request(cfg, source, LLM_PROMPT, "") {
        Ok((s, by)) => match clean_llm_title(&s) {
            Some(title) => (Subject { title, keywords, llm: Some(by), source: None }, None),
            None => (fallback(), Some("sujet : réponse du LLM vide, mots-clés utilisés".into())),
        },
        Err(e) => (fallback(), Some(format!("sujet : LLM indisponible ({e:#}), mots-clés utilisés"))),
    }
}

fn clean_llm_title(s: &str) -> Option<String> {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut l = line.trim_start_matches(['#', '-', '*', ' ']).to_string();
    for p in ["Sujet principal :", "Sujet principal:", "Sujet :", "Sujet:", "Titre :", "Titre:", "Subject:", "Topic:"] {
        if let Some(rest) = l.strip_prefix(p) {
            l = rest.trim().to_string();
        }
    }
    let l = l.trim_matches(|c: char| "\"'«»“”*`. ".contains(c)).to_string();
    let l = crate::truncate(&l, 80);
    (!l.is_empty()).then_some(l)
}

/// « Kerberoasting, Active Directory, audit » ; « Enregistrement » si rien de saillant.
pub fn title_from(keywords: &[String]) -> String {
    if keywords.is_empty() {
        return "Enregistrement".into();
    }
    let t = keywords.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => t,
    }
}

/// Minuscules sans accents (« Réunion » → « reunion »).
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfd() {
        match c {
            '\u{300}'..='\u{36f}' => {}
            'œ' | 'Œ' => out.push_str("oe"),
            'æ' | 'Æ' => out.push_str("ae"),
            'ß' => out.push_str("ss"),
            '’' => out.push('\''),
            c => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// Nom de fichier sûr : « Audit AD — Kerberoasting ! » → « audit-ad-kerberoasting ».
pub fn slug(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in fold(s).chars() {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out = out.trim_matches('-').to_string();
    if out.chars().count() > max {
        let cut: String = out.chars().take(max).collect();
        out = match cut.rfind('-') {
            Some(i) if i > max / 2 => cut[..i].to_string(),
            _ => cut,
        };
    }
    out.trim_matches('-').to_string()
}

fn stopwords() -> &'static HashSet<&'static str> {
    static S: OnceLock<HashSet<&'static str>> = OnceLock::new();
    S.get_or_init(|| {
        const FR: &str = "le la les l un une des du de d au aux ce cet cette ces c ca cela ceci celui celle ceux celles \
qui que qu quoi dont ou et mais donc or ni car si sinon alors puis ensuite aussi encore deja toujours jamais plus \
moins tres trop peu beaucoup bien mal mieux tout tous toute toutes rien personne chaque autre autres meme memes tel \
telle tels telles quel quelle quels quelles je j me m moi tu te t toi il ils elle elles lui leur leurs on nous vous \
se s soi mon ma mes ton ta tes son sa ses notre nos votre vos y en ne n pas point non oui ouais ouai ok okay bon ben \
bah euh heu hum hmm hein voila voici la ici comme comment pourquoi quand combien avec sans sous sur dans par pour \
vers chez entre avant apres pendant depuis jusque jusqu contre selon etre suis es est sommes etes sont etais etait \
etions etaient ete sera seras serons serez seront serait seraient avoir ai as a avons avez ont avais avait avions \
aviez avaient aura auras aurons aurez auront aurait auraient eu eue faire fais fait faits faite faisons faites font \
faisait ferai fera ferons feront ferait aller vais vas va allons allez vont allait ira irait dire dis dit dits disons \
dites disent disait pouvoir peux peut pouvons pouvez peuvent pouvait pourrait pourrais pourrions vouloir veux veut \
voulons voulez veulent voulait voudrais voudrait falloir faut fallait faudrait faudra voir vois voit voyez vu vue \
savoir sais sait savons savez savait mettre met mets mis mise prendre prend prends pris prise venir viens vient \
venu donner donne donnes donnez chose choses truc trucs machin genre fois moment temps peut-etre parce c-est \
quelque quelques certain certains certaine certaines plutot vraiment juste enfin effectivement exactement accord \
d-accord merci bonjour bonsoir salut revoir ah oh eh hop allez tiens ecoute ecoutez regarde regardez attends \
est-a-dire c-est-a-dire voila un deux trois quatre cinq six sept huit neuf dix cent mille premier premiere \
deuxieme dernier derniere aujourd hui aujourd-hui demain hier maintenant actuellement cote niveau partie besoin \
envie sorte facon maniere coup petit petite petits gros grand grande grands vrai vraie super cool simplement \
justement notamment surtout bref ensemble seulement souvent parfois vraiment beaucoup assez tant autant pareil \
quoi hein ouais nan non voila celle-ci celui-ci celle-la celui-la ceux-ci ceux-la la-dessus la-dedans dedans \
dessus dessous devant derriere loin pres autour lorsque puisque tandis pourtant cependant toutefois neanmoins \
ainsi voire plusieurs aucun aucune nul nulle chacun chacune quelqu-un quelqu quelquun personne gens monde";
        const EN: &str = "the a an and or but if then so of to in on at by for with from as is are was were be been \
being have has had do does did done will would can could should may might must shall i you he she it we they me him \
her us them my your his its our their mine yours this that these those there here what which who whom whose when \
where why how all any some no not yes yeah yep okay ok just like really very also too well um uh oh right gonna \
wanna gotta got get gets getting thing things stuff about into over than more most such only own same other each \
few lot lots much many one two three first last now today yesterday tomorrow kind sort way going go goes went say \
says said know think see look make made take want need let lets mean means actually basically maybe probably sure \
thanks thank hello hi bye good great nice little big something anything nothing everything someone anyone \
everyone because while though although however still even ever never always often sometimes again already yet";
        FR.split_whitespace().chain(EN.split_whitespace()).collect()
    })
}

/// Mot vide (français, anglais) ? `key` = forme repliée par [`fold`].
pub fn is_stopword(key: &str) -> bool {
    stopwords().contains(key)
}

fn word_re() -> &'static regex::Regex {
    static R: OnceLock<regex::Regex> = OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"[\p{L}\p{N}][\p{L}\p{N}_-]*|[.!?;:\n]").unwrap())
}

fn is_acronym(w: &str) -> bool {
    let n = w.chars().count();
    (2..=6).contains(&n)
        && w.chars().any(|c| c.is_alphabetic())
        && w.chars().all(|c| c.is_uppercase() || c.is_ascii_digit())
}

fn is_candidate(surface: &str, key: &str) -> bool {
    if stopwords().contains(key) || key.chars().all(|c| c.is_numeric() || c == '-') {
        return false;
    }
    key.chars().count() >= 4 || is_acronym(surface)
}

/// Pluriel ramené au singulier pour compter ensemble « compte » et « comptes ».
fn stem(key: &str) -> String {
    let n = key.chars().count();
    if n >= 5 && (key.ends_with('s') || key.ends_with('x')) && !key.ends_with("ss") {
        key[..key.len() - 1].to_string()
    } else {
        key.to_string()
    }
}

#[derive(Default)]
struct Cand {
    count: usize,
    /// Occurrences en milieu de phrase avec majuscule (nom propre, produit, sigle).
    proper: usize,
    /// Rang (en mots) de la première occurrence : le sujet est souvent annoncé d'emblée.
    first: usize,
    forms: HashMap<String, usize>,
    weight: f64,
    words: Vec<String>,
}

impl Cand {
    fn new(weight: f64, words: Vec<String>, first: usize) -> Self {
        Self { weight, words, first, ..Default::default() }
    }

    fn add(&mut self, surface: &str, proper: bool) {
        self.count += 1;
        self.proper += proper as usize;
        *self.forms.entry(surface.to_string()).or_default() += 1;
    }

    /// Forme la plus fréquente ; à égalité, celle qui porte des majuscules, puis l'ordre alphabétique.
    fn form(&self) -> String {
        let mut v: Vec<(&String, &usize)> = self.forms.iter().collect();
        v.sort_by(|a, b| {
            let up = |f: &str| f.chars().filter(|c| c.is_uppercase()).count();
            b.1.cmp(a.1).then_with(|| up(b.0).cmp(&up(a.0))).then_with(|| a.0.cmp(b.0))
        });
        v.first().map(|(f, _)| (*f).clone()).unwrap_or_default()
    }

    fn score(&self) -> f64 {
        let mut s = self.count as f64 * self.weight;
        if self.proper > 0 && self.proper * 2 >= self.count {
            s *= 1.5;
        }
        if self.first < 40 {
            s *= 1.4;
        }
        s
    }
}

fn is_capitalized(w: &str) -> bool {
    w.chars().next().is_some_and(char::is_uppercase)
}

/// Mots-clés d'un texte, du plus au moins caractéristique.
pub fn keywords(text: &str, dict: &Dictionary, max: usize) -> Vec<String> {
    let mut uni: HashMap<String, Cand> = HashMap::new();
    let mut bi: HashMap<String, Cand> = HashMap::new();
    // (clé, forme, majuscule en milieu de phrase) du mot candidat précédent
    let mut prev: Option<(String, String, bool)> = None;
    let mut total = 0usize;
    let mut pos = 0usize;
    let mut sentence_start = true;
    for m in word_re().find_iter(text) {
        let surface = m.as_str();
        if surface.len() == 1 && ".!?;:\n".contains(surface) {
            prev = None;
            sentence_start = true;
            continue;
        }
        let proper = !sentence_start && is_capitalized(surface);
        sentence_start = false;
        pos += 1;
        let key = fold(surface);
        if !is_candidate(surface, &key) {
            prev = None;
            continue;
        }
        total += 1;
        let key = stem(&key);
        let c = uni.entry(key.clone()).or_insert_with(|| {
            let len = key.chars().count().min(12) as f64;
            let w = if is_acronym(surface) { 1.6 } else { 1.0 + (len - 4.0).max(0.0) / 8.0 };
            Cand::new(w, vec![key.clone()], pos)
        });
        c.add(surface, proper);
        if let Some((pk, pf, pp)) = prev.take() {
            let words = vec![pk.clone(), key.clone()];
            let b = bi.entry(format!("{pk} {key}")).or_insert_with(|| Cand::new(2.2, words, pos));
            b.add(&format!("{pf} {surface}"), pp && proper);
        }
        prev = Some((key, surface.to_string(), proper));
    }

    // Termes du dictionnaire personnel (jargon, noms propres) : fortement favorisés.
    let folded = fold(text);
    let mut scored: Vec<(f64, String, Vec<String>)> = Vec::new();
    for term in &dict.vocabulary {
        let k = fold(term.trim());
        if k.chars().count() < 2 {
            continue;
        }
        let Ok(re) =
            regex::Regex::new(&format!(r"(?:^|[^\p{{L}}\p{{N}}]){}(?:$|[^\p{{L}}\p{{N}}])", regex::escape(&k)))
        else {
            continue;
        };
        let hits: Vec<usize> = re.find_iter(&folded).map(|m| m.start()).collect();
        if let Some(&at) = hits.first() {
            let words = k.split(|ch: char| !ch.is_alphanumeric()).filter(|w| !w.is_empty()).map(stem).collect();
            let first = folded[..at].split_whitespace().count();
            let mut c = Cand::new(3.0, words, first);
            c.count = hits.len();
            c.forms.insert(term.trim().to_string(), hits.len());
            scored.push((c.score(), c.form(), c.words));
        }
    }

    let min_uni = if total < 60 { 1 } else { 2 };
    for (_, c) in bi.into_iter().filter(|(_, c)| c.count >= 2) {
        scored.push((c.score(), c.form(), c.words));
    }
    for (_, c) in uni.into_iter().filter(|(_, c)| c.count >= min_uni) {
        scored.push((c.score(), c.form(), c.words));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (_, form, words) in scored {
        if out.len() >= max {
            break;
        }
        if words.iter().any(|w| taken.contains(w)) {
            continue;
        }
        taken.extend(words);
        out.push(form);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_strips_accents_and_punctuation() {
        assert_eq!(slug("Réunion d'équipe — Audit AD !", 60), "reunion-d-equipe-audit-ad");
        assert_eq!(slug("Cœur du sujet", 60), "coeur-du-sujet");
        assert_eq!(slug("", 60), "");
        let long = slug("analyse des chemins d'attaque dans active directory avec bloodhound et kerberoasting", 40);
        assert!(long.len() <= 40 && !long.ends_with('-'), "{long}");
    }

    #[test]
    fn keywords_prefer_jargon_and_repeated_pairs() {
        let dict = Dictionary { vocabulary: vec!["Kerberoasting".into()], ..Default::default() };
        let text = "Alors on a fait le point sur l'audit. Le kerberoasting marche sur trois comptes de service. \
Euh, donc les comptes de service ont des mots de passe faibles. On refait l'audit Active Directory demain, \
et on vérifie l'Active Directory du siège. Le kerberoasting reste la priorité.";
        let k = keywords(text, &dict, 4);
        // jargon du dictionnaire et nom propre répété en tête, dans un ordre ou l'autre
        assert!(k[..2].contains(&"Kerberoasting".to_string()), "{k:?}");
        assert!(k[..2].contains(&"Active Directory".to_string()), "{k:?}");
        assert!(k.iter().any(|w| w == "comptes service" || w == "comptes"), "{k:?}");
        assert!(!k.iter().any(|w| ["alors", "donc", "euh", "fait"].contains(&w.as_str())), "{k:?}");
    }

    #[test]
    fn title_and_llm_cleanup() {
        assert_eq!(title_from(&["kerberoasting".into(), "Active Directory".into()]), "Kerberoasting, Active Directory");
        assert_eq!(title_from(&[]), "Enregistrement");
        assert_eq!(clean_llm_title("Sujet : « Audit Active Directory ».").as_deref(), Some("Audit Active Directory"));
        assert_eq!(clean_llm_title("\n\n**Plan de remédiation AD**\nautre"), Some("Plan de remédiation AD".into()));
    }
}
