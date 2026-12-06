//! WER / CER et termes critiques (protocole de comparaison des applications de dictée).

use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

/// Normalisation pour le calcul : minuscules, NFC, apostrophes et tirets -> espaces,
/// ponctuation supprimée (sauf séparateurs décimaux entre chiffres).
pub fn normalize(text: &str) -> String {
    let t: String = text.nfc().collect::<String>().to_lowercase();
    let chars: Vec<char> = t.chars().collect();
    let mut out = String::with_capacity(t.len());
    for (i, &c) in chars.iter().enumerate() {
        let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
        let next_digit = i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
        if c.is_alphanumeric() {
            out.push(c);
        } else if (c == '.' || c == ',') && prev_digit && next_digit {
            out.push('.');
        } else if c == '%' || c == '€' || c == '$' || c == '@' {
            out.push(' ');
            out.push(c);
            out.push(' ');
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn words(text: &str) -> Vec<String> {
    normalize(text).split(' ').filter(|w| !w.is_empty()).map(String::from).collect()
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ErrorRate {
    pub rate: f64,
    pub substitutions: usize,
    pub deletions: usize,
    pub insertions: usize,
    pub reference_len: usize,
}

#[derive(Clone, Copy, Default)]
struct Cell {
    cost: u32,
    s: u32,
    d: u32,
    i: u32,
}

/// Distance d'édition (mémoire O(m)) avec ventilation substitutions / suppressions / insertions.
pub fn edit_rates<T: PartialEq>(r: &[T], h: &[T]) -> ErrorRate {
    let m = h.len();
    let mut prev: Vec<Cell> = (0..=m).map(|j| Cell { cost: j as u32, i: j as u32, ..Default::default() }).collect();
    let mut cur = vec![Cell::default(); m + 1];
    for (ri, rv) in r.iter().enumerate() {
        cur[0] = Cell { cost: ri as u32 + 1, d: ri as u32 + 1, ..Default::default() };
        for j in 1..=m {
            let sub = if *rv == h[j - 1] {
                prev[j - 1]
            } else {
                let p = prev[j - 1];
                Cell { cost: p.cost + 1, s: p.s + 1, ..p }
            };
            let del = {
                let p = prev[j];
                Cell { cost: p.cost + 1, d: p.d + 1, ..p }
            };
            let ins = {
                let p = cur[j - 1];
                Cell { cost: p.cost + 1, i: p.i + 1, ..p }
            };
            cur[j] = [sub, del, ins].into_iter().min_by_key(|c| c.cost).unwrap();
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let c = prev[m];
    let n = r.len();
    ErrorRate {
        rate: if n == 0 { if m == 0 { 0.0 } else { 1.0 } } else { c.cost as f64 / n as f64 },
        substitutions: c.s as usize,
        deletions: c.d as usize,
        insertions: c.i as usize,
        reference_len: n,
    }
}

pub fn wer(reference: &str, hypothesis: &str) -> ErrorRate {
    edit_rates(&words(reference), &words(hypothesis))
}

pub fn cer(reference: &str, hypothesis: &str) -> ErrorRate {
    let r: Vec<char> = normalize(reference).chars().collect();
    let h: Vec<char> = normalize(hypothesis).chars().collect();
    edit_rates(&r, &h)
}

/// Termes critiques présents dans la référence mais absents (ou altérés) de l'hypothèse.
/// Comparaison sensible à l'orthographe mais pas à la casse ni à la ponctuation.
pub fn missing_terms(reference: &str, hypothesis: &str, terms: &[String]) -> Vec<String> {
    let r = format!(" {} ", normalize(reference));
    let h = format!(" {} ", normalize(hypothesis));
    terms
        .iter()
        .filter(|t| {
            let n = normalize(t);
            !n.is_empty() && r.contains(&format!(" {n} ")) && !h.contains(&format!(" {n} "))
        })
        .cloned()
        .collect()
}

/// Alignement mot à mot pour l'affichage des erreurs (textes courts).
pub fn diff(reference: &str, hypothesis: &str) -> Vec<(char, String, String)> {
    let r = words(reference);
    let h = words(hypothesis);
    let (n, m) = (r.len(), h.len());
    if n * m > 4_000_000 {
        return vec![];
    }
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i as u32;
    }
    for (j, cell) in dp[0].iter_mut().enumerate().take(m + 1) {
        *cell = j as u32;
    }
    for i in 1..=n {
        for j in 1..=m {
            let c = if r[i - 1] == h[j - 1] { 0 } else { 1 };
            dp[i][j] = (dp[i - 1][j - 1] + c).min(dp[i - 1][j] + 1).min(dp[i][j - 1] + 1);
        }
    }
    let (mut i, mut j) = (n, m);
    let mut ops = Vec::new();
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && dp[i][j] == dp[i - 1][j - 1] + if r[i - 1] == h[j - 1] { 0 } else { 1 } {
            let op = if r[i - 1] == h[j - 1] { '=' } else { 'S' };
            ops.push((op, r[i - 1].clone(), h[j - 1].clone()));
            i -= 1;
            j -= 1;
        } else if i > 0 && dp[i][j] == dp[i - 1][j] + 1 {
            ops.push(('D', r[i - 1].clone(), String::new()));
            i -= 1;
        } else {
            ops.push(('I', String::new(), h[j - 1].clone()));
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p / 100.0 * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization() {
        assert_eq!(normalize("L'homme, peut-être ? 3,5 %"), "l homme peut être 3.5 %");
    }

    #[test]
    fn wer_counts() {
        let r = wer("le chat est sur le tapis", "le chat sur le grand tapis");
        assert_eq!(r.reference_len, 6);
        assert_eq!(r.deletions + r.insertions + r.substitutions, 2);
        assert!((r.rate - 2.0 / 6.0).abs() < 1e-9);
        assert_eq!(wer("Bonjour.", "bonjour").rate, 0.0);
    }

    #[test]
    fn cer_counts() {
        let r = cer("kerberoasting", "kerberoastin");
        assert_eq!(r.deletions, 1);
    }

    #[test]
    fn critical_terms() {
        let terms = vec!["Kerberoasting".to_string(), "BloodHound".to_string()];
        let m = missing_terms(
            "On fait du Kerberoasting avec BloodHound.",
            "on fait du kerbe roasting avec BloodHound",
            &terms,
        );
        assert_eq!(m, vec!["Kerberoasting".to_string()]);
    }

    #[test]
    fn diff_ops() {
        let d = diff("a b c", "a x c");
        assert_eq!(d.iter().filter(|o| o.0 == 'S').count(), 1);
    }
}
