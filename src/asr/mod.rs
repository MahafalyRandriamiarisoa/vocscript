#[cfg(feature = "full")]
pub mod models;
#[cfg(feature = "full")]
pub mod whisper;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub prob: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// Voix corrigée à la main (hub) : une nouvelle diarisation la garde.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub speaker_manual: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Word>,
    #[serde(default)]
    pub no_speech_prob: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Transcript {
    #[serde(default)]
    pub id: Option<i64>,
    pub title: String,
    pub source: String,
    pub language: String,
    pub duration_s: f64,
    pub model: String,
    pub created_at: String,
    pub processing_s: f64,
    pub segments: Vec<Segment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl Transcript {
    /// Texte brut : paragraphes séparés aux changements de locuteur et aux longues pauses.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut prev_end = 0.0;
        let mut prev_spk: Option<&str> = None;
        for (i, s) in self.segments.iter().enumerate() {
            let t = s.text.trim();
            if t.is_empty() {
                continue;
            }
            let spk = s.speaker.as_deref();
            if i > 0 && !out.is_empty() {
                if spk != prev_spk || s.start - prev_end > 3.0 {
                    out.push_str("\n\n");
                } else {
                    out.push(' ');
                }
            }
            if let Some(name) = spk
                && spk != prev_spk
            {
                out.push_str(&format!("{name} : "));
            }
            out.push_str(t);
            prev_end = s.end;
            prev_spk = spk;
        }
        out
    }

    pub fn speakers(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for s in &self.segments {
            if let Some(sp) = &s.speaker
                && !v.contains(sp)
            {
                v.push(sp.clone());
            }
        }
        v
    }
}

/// Options de reconnaissance.
#[derive(Debug, Clone)]
pub struct AsrOptions {
    pub language: Option<String>,
    pub translate: bool,
    pub prompt: String,
    pub word_timestamps: bool,
    /// Longueur max d'un segment en caractères (0 = libre).
    pub max_len: usize,
    pub threads: usize,
    pub vad: bool,
    /// 0 = décodage glouton ; >1 = beam search.
    pub beam_size: u32,
    /// Supprime les annotations seules ([Musique], (rires)...).
    pub drop_annotations: bool,
    /// Prises courtes (< 30 s) : contexte audio de l'encodeur réduit à la durée réelle
    /// (latence divisée sur la dictée).
    pub adaptive_audio_ctx: bool,
    /// Seuil de probabilité de parole du VAD Silero : `VAD_THRESHOLD` pour les fichiers ; plus
    /// bas, la parole faible (voix basse, micro plus loin) est gardée.
    pub vad_threshold: f32,
}

/// Seuil du VAD Silero des fichiers, des réunions et de l'écoute continue.
pub const VAD_THRESHOLD: f32 = 0.5;

impl Default for AsrOptions {
    fn default() -> Self {
        Self {
            language: Some("fr".into()),
            translate: false,
            prompt: String::new(),
            word_timestamps: false,
            max_len: 0,
            threads: 4,
            vad: true,
            beam_size: 5,
            drop_annotations: false,
            adaptive_audio_ctx: false,
            vad_threshold: VAD_THRESHOLD,
        }
    }
}

/// Clé de comparaison d'un mot : minuscules, lettres et chiffres seulement.
fn word_key(w: &str) -> String {
    w.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Une phrase répétée de suite est-elle une boucle ? Phrase d'au moins 4 mots : dès la
/// 2e occurrence ; plus courte (« Non. Non. ») : à partir de la 3e.
fn is_loop(words: usize, run: usize) -> bool {
    if words >= 4 { run >= 2 } else { run >= 3 }
}

/// Indices des mots à garder une fois retirées les boucles de répétition de Whisper :
/// phrases identiques à la suite (« Récupère le design de la gemme actuelle. » ×9, vu le
/// 17/11) et groupes de mots répétés sans ponctuation (« le design le design le design… »).
fn keep_without_loops(tokens: &[&str]) -> Vec<usize> {
    let keys: Vec<String> = tokens.iter().map(|t| word_key(t)).collect();
    // 1) phrases (coupées après . ! ? …)
    let mut sentences: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        if t.ends_with(['.', '!', '?', '…']) || i + 1 == tokens.len() {
            sentences.push((start, i + 1));
            start = i + 1;
        }
    }
    let mut kept: Vec<usize> = Vec::with_capacity(tokens.len());
    let mut prev: Option<String> = None;
    let mut run = 0;
    for (a, b) in sentences {
        let key = keys[a..b].iter().filter(|k| !k.is_empty()).cloned().collect::<Vec<_>>().join(" ");
        if !key.is_empty() && prev.as_deref() == Some(key.as_str()) {
            run += 1;
        } else {
            run = 1;
            prev = Some(key);
        }
        let n = keys[a..b].iter().filter(|k| !k.is_empty()).count();
        if !is_loop(n, run) {
            kept.extend(a..b);
        }
    }
    // 2) groupes de 1 à 8 mots répétés à la suite, sans ponctuation entre eux
    let mut out = Vec::with_capacity(kept.len());
    let mut i = 0;
    while i < kept.len() {
        let mut skip_to = None;
        for n in 1..=8usize {
            if i + 2 * n > kept.len() {
                break;
            }
            let group = |j: usize| -> Vec<&str> { kept[j..j + n].iter().map(|&k| keys[k].as_str()).collect() };
            let first = group(i);
            if first.iter().any(|k| k.is_empty()) {
                continue;
            }
            let mut reps = 1;
            while i + (reps + 1) * n <= kept.len() && group(i + reps * n) == first {
                reps += 1;
            }
            let min = if n >= 3 { 3 } else { 4 };
            if reps >= min {
                skip_to = Some((n, i + reps * n));
                break;
            }
        }
        match skip_to {
            Some((n, end)) => {
                out.extend_from_slice(&kept[i..i + n]);
                i = end;
            }
            None => {
                out.push(kept[i]);
                i += 1;
            }
        }
    }
    out
}

/// Retire les boucles de répétition d'un texte (voir [`keep_without_loops`]).
pub fn collapse_repeats(text: &str) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let keep = keep_without_loops(&tokens);
    if keep.len() == tokens.len() {
        return text.to_string();
    }
    let mut s = keep.iter().map(|&i| tokens[i]).collect::<Vec<_>>().join(" ");
    // la dernière phrase gardée peut avoir perdu sa ponctuation finale : on la reprend
    if let Some(last) = tokens.last().and_then(|t| t.chars().last()).filter(|c| ".!?…".contains(*c))
        && !s.ends_with(['.', '!', '?', '…'])
    {
        s.push(last);
    }
    s
}

/// Boucles de répétition dans une liste de segments : à l'intérieur de chaque segment, puis
/// segments identiques à la suite (même règle que pour les phrases).
pub fn drop_repeats(segments: &mut Vec<Segment>) {
    for s in segments.iter_mut() {
        let tokens: Vec<&str> = s.text.split_whitespace().collect();
        let keep = keep_without_loops(&tokens);
        if keep.len() == tokens.len() {
            continue;
        }
        if s.words.len() == tokens.len() {
            let words = std::mem::take(&mut s.words);
            s.words = keep.iter().map(|&i| words[i].clone()).collect();
        }
        s.text = collapse_repeats(&s.text);
    }
    let mut prev: Option<String> = None;
    let mut run = 0;
    segments.retain(|s| {
        let key = s.text.split_whitespace().map(word_key).filter(|k| !k.is_empty()).collect::<Vec<_>>().join(" ");
        if key.is_empty() {
            return true;
        }
        if prev.as_deref() == Some(key.as_str()) {
            run += 1;
        } else {
            run = 1;
            prev = Some(key.clone());
        }
        !is_loop(key.split(' ').count(), run)
    });
}

/// Hallucinations connues de Whisper sur du silence (sous-titres de jeux d'entraînement).
pub fn is_hallucination(text: &str, no_speech_prob: f32) -> bool {
    let t = text.trim().to_lowercase();
    // Ni lettre ni chiffre (« ... », « … », « - », « ! ») : jamais de la parole. Sur une prise
    // silencieuse amplifiée (mode chuchoté), Whisper sort souvent « ... » avec une probabilité de
    // non-parole basse : le filtre ci-dessous ne suffisait pas et « ... » était collé.
    if !t.chars().any(char::is_alphanumeric) {
        return true;
    }
    const ALWAYS: &[&str] = &[
        "amara.org",
        "sous-titrage st'",
        "sous-titres réalisés",
        "sous-titres par",
        "sous-titrage société radio-canada",
        "subtitles by",
        "transcription by castingwords",
        "www.mooji.org",
    ];
    if ALWAYS.iter().any(|p| t.contains(p)) {
        return true;
    }
    const IF_SILENT: &[&str] = &[
        "merci d'avoir regardé",
        "merci de votre attention",
        "abonnez-vous",
        "thanks for watching",
        "thank you for watching",
        "thank you.",
        "merci.",
        "...",
    ];
    no_speech_prob > 0.45 && IF_SILENT.iter().any(|p| t.contains(p) || t == *p)
}

pub fn is_annotation(text: &str) -> bool {
    let t = text.trim();
    let wrapped = |o: char, c: char| t.starts_with(o) && t.ends_with(c) && !t[1..t.len() - 1].contains(c);
    t.len() >= 2
        && (wrapped('[', ']')
            || wrapped('(', ')')
            || wrapped('*', '*')
            || t == "♪"
            || t.chars().all(|c| c == '♪' || c.is_whitespace()))
}

pub fn fmt_ts(secs: f64, sep: char, hours_always: bool) -> String {
    let ms_total = (secs.max(0.0) * 1000.0).round() as u64;
    let h = ms_total / 3_600_000;
    let m = (ms_total / 60_000) % 60;
    let s = (ms_total / 1000) % 60;
    let ms = ms_total % 1000;
    if hours_always || h > 0 {
        format!("{h:02}:{m:02}:{s:02}{sep}{ms:03}")
    } else {
        format!("{m:02}:{s:02}{sep}{ms:03}")
    }
}

/// Horodatage court lisible : 1:02:03 ou 02:03.
pub fn fmt_clock(secs: f64) -> String {
    let t = secs.max(0.0) as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

/// Analyse "90", "1:30", "01:02:03.5" en secondes.
pub fn parse_ts(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    let mut total = 0.0;
    for p in &parts {
        total = total * 60.0 + p.replace(',', ".").parse::<f64>().ok()?;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_only_is_never_speech() {
        for t in ["...", " … ", "-", "!", "?!", ". . .", ""] {
            assert!(is_hallucination(t, 0.0), "{t:?}");
        }
        for t in ["Oui.", "42", "D'accord...", "OK !"] {
            assert!(!is_hallucination(t, 0.0), "{t:?}");
        }
        assert!(is_hallucination(" Sous-titres réalisés par la communauté d'Amara.org", 0.0));
        assert!(is_hallucination("Merci.", 0.9) && !is_hallucination("Merci.", 0.1));
    }

    #[test]
    fn whisper_loops_are_collapsed() {
        let s = "Non, parce que la gemme actuelle, elle ressemble pas à ce que t'as montré. Récupère le design de la gemme actuelle. Récupère le design de la gemme actuelle. Récupère le design de la gemme actuelle. Récupère le design de la gemme actuelle.";
        assert_eq!(
            collapse_repeats(s),
            "Non, parce que la gemme actuelle, elle ressemble pas à ce que t'as montré. Récupère le design de la gemme actuelle."
        );
        assert_eq!(collapse_repeats("il faut le design le design le design le design le design"), "il faut le design");
        assert_eq!(collapse_repeats("Merci merci merci merci merci."), "Merci.");
        // parole normale intacte
        for t in [
            "Non. Non. C'est bon.",
            "Oui oui, très bien.",
            "Bon, bon, bon, on y va.",
            "Il faut que les plantes grimpent sur les gemmes, sur les gemmes du haut.",
            "vous vous en souvenez ?",
        ] {
            assert_eq!(collapse_repeats(t), t);
        }
    }

    #[test]
    fn repeated_segments_are_dropped() {
        let seg = |t: &str| Segment { text: t.into(), ..Default::default() };
        let mut v = vec![
            seg("Récupère le design de la gemme actuelle."),
            seg("Récupère le design de la gemme actuelle."),
            seg("Récupère le design de la gemme actuelle."),
            seg("Et voilà."),
        ];
        drop_repeats(&mut v);
        let t: Vec<_> = v.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(t, ["Récupère le design de la gemme actuelle.", "Et voilà."]);
    }
}
