//! Nettoyage déterministe (sans LLM) : hésitations, commandes vocales, typographie.
//!
//! Les commandes vocales ne sont reconnues qu'en position « isolée », c'est-à-dire entourées
//! de ponctuation ou en début/fin de dictée (« Bonjour. Nouvelle ligne. Merci »). Ainsi
//! « ajoute une nouvelle ligne au fichier » ou « l'erreur est à la ligne 42 » restent intacts.

use crate::config::Cleanup;
use regex::Regex;
use std::sync::LazyLock;

const NL: char = '\u{E001}'; // retour à la ligne (provisoire)
const PARA: char = '\u{E002}'; // nouveau paragraphe
const BULLET: char = '\u{E003}'; // puce
const ERASE: char = '\u{E004}'; // efface la phrase précédente

// Ponctuation (ou marqueur provisoire) servant de frontière à une commande vocale.
const B: &str = r"[.,;:!?…\x{E001}-\x{E004}]";

fn cmd_regex(phrases: &str) -> Regex {
    Regex::new(&format!(r"(?i)(^|{B})\s*(?:{phrases})\s*(?:{B}+|$)\s*")).unwrap()
}

static RE_PARA: LazyLock<Regex> = LazyLock::new(|| cmd_regex(r"nouveau paragraphe|new paragraph|saut de paragraphe"));
static RE_DOT_NL: LazyLock<Regex> = LazyLock::new(|| cmd_regex(r"point à la ligne|point a la ligne"));
static RE_NL: LazyLock<Regex> = LazyLock::new(|| {
    cmd_regex(r"nouvelle ligne|à la ligne|a la ligne|retour à la ligne|retour a la ligne|new line|newline|next line")
});
static RE_BULLET: LazyLock<Regex> = LazyLock::new(|| cmd_regex(r"nouvelle puce|puce|bullet point|next bullet|tiret"));
static RE_ERASE: LazyLock<Regex> = LazyLock::new(|| {
    cmd_regex(
        r"efface ça|efface ca|efface la dernière phrase|supprime ça|supprime la dernière phrase|scratch that|delete that",
    )
});

static RE_FILLERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|[\s,;(])(?:euh+m?|heu+m?|hum+|hmm+|mmh+|um+|uh+m?|erm+|ehm+|e(?:[\s]*,))(?:[\s]*[,.…]+)?(\s|$)")
        .unwrap()
});

static SPOKEN_PUNCT: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let items: &[(&str, &str)] = &[
        (r"point d'interrogation|point d’interrogation|question mark", "?"),
        (r"point d'exclamation|point d’exclamation|exclamation mark|exclamation point", "!"),
        (r"points de suspension", "…"),
        (r"point-virgule|point virgule|semicolon", ";"),
        (r"deux-points|deux points", ":"),
        (r"virgule|comma", ","),
        (r"ouvrez les guillemets|ouvrir les guillemets|open quote", "« "),
        (r"fermez les guillemets|fermer les guillemets|close quote", " »"),
        (r"ouvrez la parenthèse|ouvrir la parenthèse|open parenthesis", "("),
        (r"fermez la parenthèse|fermer la parenthèse|close parenthesis", ")"),
        (r"point final|full stop|period", "."),
    ];
    items.iter().map(|(p, r)| (Regex::new(&format!(r"(?i)[\s,]*\b(?:{p})\b[\s,.]*")).unwrap(), *r)).collect()
});

pub fn clean(text: &str, opts: &Cleanup) -> String {
    let mut t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if opts.voice_commands {
        t = apply_voice_commands(&t);
    }
    if opts.spoken_punctuation {
        for (re, rep) in SPOKEN_PUNCT.iter() {
            let r = match *rep {
                "« " => " « ".to_string(),
                " »" => " » ".to_string(),
                "(" => " (".to_string(),
                ")" => ") ".to_string(),
                x => format!("{x} "),
            };
            t = re.replace_all(&t, r.as_str()).into_owned();
        }
    }
    if opts.remove_fillers {
        t = remove_fillers(&t, &opts.extra_fillers);
    }
    tidy(&t)
}

fn apply_voice_commands(input: &str) -> String {
    let mut t = input.to_string();
    // Plusieurs passes : deux commandes consécutives partagent la ponctuation qui les sépare.
    for _ in 0..8 {
        let before = t.clone();
        t = RE_ERASE.replace_all(&t, |c: &regex::Captures| format!("{}{ERASE}", keep_final(&c[1]))).into_owned();
        t = RE_PARA.replace_all(&t, |c: &regex::Captures| format!("{}{PARA}", keep_final(&c[1]))).into_owned();
        t = RE_DOT_NL.replace_all(&t, |c: &regex::Captures| format!("{}.{NL}", strip_comma(&c[1]))).into_owned();
        t = RE_NL.replace_all(&t, |c: &regex::Captures| format!("{}{NL}", keep_final(&c[1]))).into_owned();
        t = RE_BULLET.replace_all(&t, |c: &regex::Captures| format!("{}{BULLET}", keep_final(&c[1]))).into_owned();
        if t == before {
            break;
        }
    }
    // « efface ça » : supprime la phrase qui précède le marqueur.
    while let Some(pos) = t.find(ERASE) {
        let head = &t[..pos];
        let trimmed = head.trim_end_matches(['.', '!', '?', '…', ' ']);
        let cut = trimmed
            .rfind(['.', '!', '?', '…', NL, PARA, BULLET])
            .map(|i| i + trimmed[i..].chars().next().unwrap().len_utf8())
            .unwrap_or(0);
        let rest = t[pos + ERASE.len_utf8()..].trim_start().to_string();
        let kept = t[..cut].trim_end().to_string();
        t = if kept.is_empty() { rest } else { format!("{kept} {rest}") };
    }
    t.replace(PARA, "\n\n").replace(NL, "\n").replace(BULLET, "\n- ")
}

/// Garde la ponctuation finale (. ! ? …) précédant une commande, abandonne virgules et points-virgules.
fn keep_final(p: &str) -> String {
    p.trim().chars().filter(|c| matches!(c, '.' | '!' | '?' | '…' | ':' | '\u{E001}'..='\u{E004}')).collect()
}

fn strip_comma(p: &str) -> String {
    p.trim().chars().filter(|c| matches!(c, '!' | '?' | '\u{E001}'..='\u{E004}')).collect()
}

fn remove_fillers(t: &str, extra: &[String]) -> String {
    let mut out = t.to_string();
    for _ in 0..3 {
        let n = RE_FILLERS.replace_all(&out, "$1$2").into_owned();
        if n == out {
            break;
        }
        out = n;
    }
    for f in extra.iter().filter(|f| !f.trim().is_empty()) {
        if let Ok(re) = Regex::new(&format!(r"(?i)(^|[\s,;(]){}(?:[\s]*[,.…]+)?(\s|$)", regex::escape(f.trim()))) {
            out = re.replace_all(&out, "$1$2").into_owned();
        }
    }
    out
}

static RE_SPACE_BEFORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+([,.)])").unwrap());
static RE_DOUBLE_PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r",\s*([,.!?;:])").unwrap());
static RE_MULTI_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]{2,}").unwrap());
static RE_LEADING_PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]*[,;]+[ \t]*").unwrap());

/// Typographie de base : espaces, ponctuation doublée, majuscules en début de phrase/ligne.
pub fn tidy(t: &str) -> String {
    let mut s = RE_DOUBLE_PUNCT.replace_all(t, "$1").into_owned();
    s = RE_SPACE_BEFORE.replace_all(&s, "$1").into_owned();
    s = RE_MULTI_SPACE.replace_all(&s, " ").into_owned();
    s = RE_LEADING_PUNCT.replace_all(&s, "").into_owned();
    let lines: Vec<String> = s.split('\n').map(|l| l.trim().to_string()).collect();
    s = lines.join("\n");
    // supprime les lignes vides en trop (3+ retours -> paragraphe)
    while s.contains("\n\n\n") {
        s = s.replace("\n\n\n", "\n\n");
    }
    capitalize_sentences(s.trim())
}

fn capitalize_sentences(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut cap = true;
    let mut prev = ' ';
    for c in s.chars() {
        if cap && c.is_alphabetic() {
            out.extend(c.to_uppercase());
            cap = false;
        } else {
            out.push(c);
            if c.is_alphanumeric() {
                cap = false;
            }
        }
        if c == '\n' || (matches!(prev, '.' | '!' | '?' | '…') && c == ' ') {
            cap = true;
        }
        // « - » en début de ligne (puce) : la majuscule s'applique au mot suivant.
        prev = c;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Cleanup {
        Cleanup::default()
    }

    #[test]
    fn newline_commands() {
        assert_eq!(
            clean("Bonjour Paul. Nouvelle ligne. Je voulais te dire merci.", &opts()),
            "Bonjour Paul.\nJe voulais te dire merci."
        );
        assert_eq!(clean("Bonjour, nouveau paragraphe, à demain.", &opts()), "Bonjour\n\nÀ demain.");
        assert_eq!(clean("Premier point. Point à la ligne. Second", &opts()), "Premier point.\nSecond");
    }

    #[test]
    fn commands_not_triggered_in_normal_speech() {
        let s = "Ajoute une nouvelle ligne au fichier, l'erreur est à la ligne 42.";
        assert_eq!(clean(s, &opts()), s);
    }

    #[test]
    fn bullets() {
        assert_eq!(clean("Courses : puce, pain. Puce, lait.", &opts()), "Courses :\n- Pain.\n- Lait.");
    }

    #[test]
    fn erase_previous_sentence() {
        assert_eq!(clean("Rendez-vous mardi. Efface ça. Rendez-vous jeudi.", &opts()), "Rendez-vous jeudi.");
        assert_eq!(clean("Bonjour. Rendez-vous mardi. Efface ça. Jeudi.", &opts()), "Bonjour. Jeudi.");
    }

    #[test]
    fn fillers() {
        assert_eq!(clean("Euh, je pense que, euh, c'est bon.", &opts()), "Je pense que, c'est bon.");
        assert_eq!(clean("So um I think uh it works", &opts()), "So I think it works");
        // « Euh » parfois transcrit « E, » par Whisper
        assert_eq!(clean("Bonjour Paul. E, je lance l'analyse.", &opts()), "Bonjour Paul. Je lance l'analyse.");
        assert_eq!(clean("La lettre e est muette.", &opts()), "La lettre e est muette.");
        // « hum » au milieu d'un mot ne doit pas être touché
        assert_eq!(clean("C'est humain.", &opts()), "C'est humain.");
    }

    #[test]
    fn spoken_punctuation_opt_in() {
        let mut o = opts();
        o.spoken_punctuation = true;
        assert_eq!(clean("Tu viens demain point d'interrogation", &o), "Tu viens demain?");
    }
}
