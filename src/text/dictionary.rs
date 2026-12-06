//! Dictionnaire personnel : prompt de vocabulaire pour Whisper, remplacements exacts, snippets
//! et correction approximative des termes (« blood hound » -> « BloodHound »).

use crate::config::Dictionary;
use regex::Regex;
use std::sync::LazyLock;

/// Prompt initial Whisper : oriente la reconnaissance vers le vocabulaire de l'utilisateur.
pub fn whisper_prompt(dict: &Dictionary, extra: &str) -> String {
    let mut terms: Vec<&str> = dict.vocabulary.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    for v in dict.replacements.values() {
        if !terms.contains(&v.as_str()) && v.len() < 40 && !v.contains('\n') {
            terms.push(v);
        }
    }
    let mut p = String::new();
    if !terms.is_empty() {
        p.push_str("Glossaire : ");
        for (i, t) in terms.iter().enumerate() {
            if p.len() + t.len() > 700 {
                break;
            }
            if i > 0 {
                p.push_str(", ");
            }
            p.push_str(t);
        }
        p.push('.');
    }
    if !extra.trim().is_empty() {
        if !p.is_empty() {
            p.push(' ');
        }
        p.push_str(extra.trim());
    }
    p
}

/// Recherche insensible à la casse d'une expression, limitée aux frontières de mots.
fn phrase_regex(phrase: &str) -> Option<Regex> {
    let p = phrase.trim();
    if p.is_empty() {
        return None;
    }
    // Les espaces de l'expression tolèrent tiret, virgule, espaces multiples ou absence d'espace
    // (« blue doon » trouve aussi « BlueDoon » et « blue-doon »).
    let body = p.split_whitespace().map(regex::escape).collect::<Vec<_>>().join(r"[\s\-,]*");
    Regex::new(&format!(r"(?i)(^|[^\p{{L}}\p{{N}}_])({body})([^\p{{L}}\p{{N}}_]|$)")).ok()
}

fn replace_phrase(text: &str, phrase: &str, replacement: &str) -> String {
    let Some(re) = phrase_regex(phrase) else { return text.to_string() };
    // Boucle : les frontières consommées empêchent les occurrences adjacentes d'être vues en une passe.
    let mut out = text.to_string();
    for _ in 0..4 {
        let n = re.replace_all(&out, |c: &regex::Captures| format!("{}{}{}", &c[1], replacement, &c[3])).into_owned();
        if n == out {
            break;
        }
        out = n;
    }
    out
}

pub fn apply(text: &str, dict: &Dictionary, fuzzy: bool, threshold: f64) -> String {
    apply_snippets(&apply_terms(text, dict, fuzzy, threshold), dict)
}

/// Remplacements exacts puis vocabulaire (casse canonique, correction approximative).
pub fn apply_terms(text: &str, dict: &Dictionary, fuzzy: bool, threshold: f64) -> String {
    let mut t = text.to_string();
    let mut reps: Vec<(&String, &String)> = dict.replacements.iter().collect();
    reps.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    for (k, v) in reps {
        t = replace_phrase(&t, k, v);
    }
    if !dict.vocabulary.is_empty() {
        t = fix_vocabulary(&t, &dict.vocabulary, if fuzzy { threshold } else { 1.0 });
    }
    t
}

pub fn apply_snippets(text: &str, dict: &Dictionary) -> String {
    let mut t = text.to_string();
    let mut snips: Vec<(&String, &String)> = dict.snippets.iter().collect();
    snips.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    for (k, v) in snips {
        t = replace_snippet(&t, k, v);
    }
    t
}

/// Un snippet remplace la phrase déclencheuse ; s'il constitue toute la dictée, la ponctuation
/// ajoutée par Whisper (« Ma signature. ») est absorbée.
fn replace_snippet(text: &str, trigger: &str, expansion: &str) -> String {
    let norm = |s: &str| s.trim().trim_end_matches(['.', '!', '?', '…']).trim().to_lowercase();
    if norm(text) == norm(trigger) {
        return expansion.to_string();
    }
    let p = trigger.trim();
    if p.is_empty() {
        return text.to_string();
    }
    let body = p.split_whitespace().map(regex::escape).collect::<Vec<_>>().join(r"[\s\-,]*");
    // La ponctuation finale ajoutée par Whisper après le déclencheur est absorbée.
    let Ok(re) = Regex::new(&format!(r"(?i)(^|[^\p{{L}}\p{{N}}_])({body})[.!?…]?([^\p{{L}}\p{{N}}_]|$)")) else {
        return text.to_string();
    };
    re.replace_all(text, |c: &regex::Captures| format!("{}{}{}", &c[1], expansion, &c[3])).into_owned()
}

static RE_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}_]+").unwrap());

fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn fix_vocabulary(text: &str, vocab: &[String], threshold: f64) -> String {
    let words: Vec<(usize, usize)> = RE_WORD.find_iter(text).map(|m| (m.start(), m.end())).collect();
    if words.is_empty() {
        return text.to_string();
    }
    struct Cand {
        start: usize,
        end: usize,
        term: String,
        score: f64,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for term in vocab {
        let term = term.trim();
        let tq = squash(term);
        if tq.len() < 3 {
            continue;
        }
        let k = RE_WORD.find_iter(term).count().max(1);
        let sizes = k.saturating_sub(1).max(1)..=(k + 2);
        for n in sizes {
            if n > words.len() {
                break;
            }
            for i in 0..=(words.len() - n) {
                let (s, e) = (words[i].0, words[i + n - 1].1);
                let span = &text[s..e];
                // Les mots doivent être séparés par des espaces/tirets simples (pas une phrase).
                if span.contains(['.', ',', ';', ':', '!', '?', '\n']) {
                    continue;
                }
                let sq = squash(span);
                let (a, b) = (sq.chars().count(), tq.chars().count());
                if a.abs_diff(b) as f64 > (b as f64 * 0.3).max(1.0) {
                    continue;
                }
                let score = if sq == tq {
                    1.0
                } else if tq.chars().count() >= 5 && threshold < 1.0 {
                    strsim::normalized_damerau_levenshtein(&sq, &tq)
                } else {
                    0.0
                };
                if score >= threshold.min(1.0) && span != term {
                    // le premier caractère doit correspondre (évite « entre » -> « Entra »)
                    if sq.chars().next() != tq.chars().next() {
                        continue;
                    }
                    cands.push(Cand { start: s, end: e, term: term.to_string(), score });
                }
            }
        }
    }
    if cands.is_empty() {
        return text.to_string();
    }
    cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap().then((b.end - b.start).cmp(&(a.end - a.start))));
    let mut chosen: Vec<Cand> = Vec::new();
    for c in cands {
        if chosen.iter().all(|x| c.end <= x.start || c.start >= x.end) {
            chosen.push(c);
        }
    }
    chosen.sort_by_key(|c| std::cmp::Reverse(c.start));
    let mut out = text.to_string();
    for c in chosen {
        out.replace_range(c.start..c.end, &c.term);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> Dictionary {
        let mut d = Dictionary {
            vocabulary: vec!["Kerberoasting".into(), "BloodHound".into(), "Entra ID".into(), "OSCP".into()],
            ..Default::default()
        };
        d.replacements.insert("mimi katz".into(), "Mimikatz".into());
        d.snippets.insert("ma signature".into(), "Cordialement,\nM. R.".into());
        d
    }

    #[test]
    fn vocabulary_squash_and_case() {
        let d = dict();
        assert_eq!(
            apply("on lance blood hound puis du kerbe roasting", &d, true, 0.88),
            "on lance BloodHound puis du Kerberoasting"
        );
        assert_eq!(apply("certification oscp et entra id", &d, true, 0.88), "certification OSCP et Entra ID");
    }

    #[test]
    fn vocabulary_does_not_overcorrect() {
        let d = dict();
        let s = "Il faut entrer dans la salle, entre midi et deux.";
        assert_eq!(apply(s, &d, true, 0.88), s);
    }

    #[test]
    fn fuzzy_close_spelling() {
        let d = dict();
        assert_eq!(apply("du kerberoastin sur le domaine", &d, true, 0.88), "du Kerberoasting sur le domaine");
    }

    #[test]
    fn replacements_and_snippets() {
        let d = dict();
        assert_eq!(apply("lance mimi katz", &d, true, 0.88), "lance Mimikatz");
        assert_eq!(apply("lance MimiKatz puis mimi-katz", &d, true, 0.88), "lance Mimikatz puis Mimikatz");
        assert_eq!(apply("Ma signature.", &d, true, 0.88), "Cordialement,\nM. R.");
        assert_eq!(apply("Merci. Ma signature", &d, true, 0.88), "Merci. Cordialement,\nM. R.");
        assert_eq!(apply("Merci. Ma signature.", &d, true, 0.88), "Merci. Cordialement,\nM. R.");
    }

    #[test]
    fn prompt_contains_terms() {
        let p = whisper_prompt(&dict(), "");
        assert!(p.starts_with("Glossaire : Kerberoasting, BloodHound"));
        assert!(p.contains("Mimikatz"));
    }
}
