//! Exports : txt, srt, vtt, json, md, html (éditeur autonome avec lecture synchronisée), csv, docx.

use crate::asr::{Transcript, fmt_clock, fmt_ts};
use anyhow::{Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FORMATS: &[&str] = &["txt", "srt", "vtt", "json", "md", "html", "csv", "docx"];

#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    /// Horodatages dans le TXT.
    pub timestamps_in_txt: bool,
    /// Marque les pauses > N s (txt, md, html).
    pub pause_marker_s: f64,
}

pub fn parse_formats(list: &[String]) -> Result<Vec<String>> {
    let mut v = Vec::new();
    for f in list.iter().flat_map(|s| s.split(',')) {
        let f = f.trim().to_lowercase();
        let f = match f.as_str() {
            "markdown" => "md".to_string(),
            "text" => "txt".to_string(),
            "word" => "docx".to_string(),
            _ => f,
        };
        if f.is_empty() {
            continue;
        }
        if !FORMATS.contains(&f.as_str()) {
            bail!("format inconnu : {f} (disponibles : {})", FORMATS.join(", "));
        }
        if !v.contains(&f) {
            v.push(f);
        }
    }
    Ok(v)
}

/// Rendu textuel d'un format (tous sauf docx).
pub fn render(t: &Transcript, format: &str, o: &ExportOptions) -> Result<String> {
    Ok(match format {
        "txt" => to_txt(t, o),
        "srt" => to_srt(t),
        "vtt" => to_vtt(t),
        "json" => serde_json::to_string_pretty(t)?,
        "md" => to_md(t, o),
        "html" => to_html(t, o, None),
        "csv" => to_csv(t),
        f => bail!("rendu texte indisponible pour {f}"),
    })
}

pub fn write_all(
    t: &Transcript,
    formats: &[String],
    out_dir: &Path,
    stem: &str,
    o: &ExportOptions,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(out_dir)?;
    let mut written = Vec::new();
    for f in formats {
        let path = out_dir.join(format!("{stem}.{f}"));
        if f == "docx" {
            write_docx(t, &path)?;
        } else if f == "html" {
            // lien relatif vers le média source pour la lecture synchronisée
            let media = relative_media(&path, &t.source);
            std::fs::write(&path, to_html(t, o, media.as_deref()))?;
        } else {
            std::fs::write(&path, render(t, f, o)?)?;
        }
        written.push(path);
    }
    Ok(written)
}

fn relative_media(html_path: &Path, source: &str) -> Option<String> {
    let src = Path::new(source);
    if !src.is_file() {
        return None;
    }
    let dir = html_path.parent()?.canonicalize().ok()?;
    let src = src.canonicalize().ok()?;
    if let Ok(rel) = src.strip_prefix(&dir) {
        return Some(rel.to_string_lossy().into_owned());
    }
    Some(format!("file://{}", src.display()))
}

/// Itère les segments en insérant des marqueurs de pause.
fn with_pauses(t: &Transcript, pause: f64) -> Vec<(Option<f64>, usize)> {
    let mut v = Vec::new();
    let mut prev_end: Option<f64> = None;
    for (i, s) in t.segments.iter().enumerate() {
        if pause > 0.0
            && let Some(pe) = prev_end
        {
            let gap = s.start - pe;
            if gap >= pause {
                v.push((Some(gap), i));
            }
        }
        v.push((None, i));
        prev_end = Some(s.end);
    }
    v
}

fn fmt_pause(g: f64) -> String {
    format!("(pause {:.1} s)", g).replace('.', ",")
}

/// Réécrit les exports déjà présents dans `dir` (ex. après diarisation) : mêmes noms, mêmes formats.
/// Seuls les noms que vocscript donne à ses exports sont touchés (`transcription.*` ou le nom du
/// fichier audio) : un autre .txt ou .json du dossier n'est jamais écrasé.
pub fn rewrite_existing(t: &Transcript, dir: &Path) -> Result<Vec<PathBuf>> {
    const KNOWN: [&str; 8] = ["txt", "srt", "vtt", "json", "md", "csv", "html", "docx"];
    let own = Path::new(&t.source).file_stem().and_then(|s| s.to_str()).unwrap_or("transcription");
    let mut by_stem: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for e in std::fs::read_dir(dir)?.flatten() {
        let p = e.path();
        let (Some(stem), Some(ext)) = (p.file_stem().and_then(|s| s.to_str()), p.extension().and_then(|s| s.to_str()))
        else {
            continue;
        };
        if KNOWN.contains(&ext) && (stem == "transcription" || stem == own) {
            by_stem.entry(stem.to_string()).or_default().push(ext.to_string());
        }
    }
    let mut out = Vec::new();
    for (stem, formats) in by_stem {
        out.extend(write_all(t, &formats, dir, &stem, &Default::default())?);
    }
    Ok(out)
}

pub fn to_txt(t: &Transcript, o: &ExportOptions) -> String {
    if !o.timestamps_in_txt && o.pause_marker_s <= 0.0 {
        let mut s = t.text();
        s.push('\n');
        return s;
    }
    let mut out = String::new();
    let mut prev_spk: Option<&str> = None;
    for (pause, i) in with_pauses(t, o.pause_marker_s) {
        if let Some(g) = pause {
            out.push_str(&fmt_pause(g));
            out.push('\n');
            continue;
        }
        let s = &t.segments[i];
        if o.timestamps_in_txt {
            out.push_str(&format!("[{}] ", fmt_clock(s.start)));
        }
        if let Some(sp) = s.speaker.as_deref()
            && (Some(sp) != prev_spk || o.timestamps_in_txt)
        {
            out.push_str(&format!("{sp} : "));
        }
        prev_spk = s.speaker.as_deref();
        out.push_str(s.text.trim());
        out.push('\n');
    }
    out
}

fn cue_text(s: &crate::asr::Segment) -> String {
    match &s.speaker {
        Some(sp) => format!("{sp} : {}", s.text.trim()),
        None => s.text.trim().to_string(),
    }
}

pub fn to_srt(t: &Transcript) -> String {
    let mut out = String::new();
    for (n, s) in t.segments.iter().filter(|s| !s.text.trim().is_empty()).enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            n + 1,
            fmt_ts(s.start, ',', true),
            fmt_ts(s.end.max(s.start + 0.2), ',', true),
            cue_text(s)
        ));
    }
    out
}

pub fn to_vtt(t: &Transcript) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for s in t.segments.iter().filter(|s| !s.text.trim().is_empty()) {
        let body = match &s.speaker {
            Some(sp) => format!("<v {}>{}", sp, s.text.trim()),
            None => s.text.trim().to_string(),
        };
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            fmt_ts(s.start, '.', true),
            fmt_ts(s.end.max(s.start + 0.2), '.', true),
            body
        ));
    }
    out
}

pub fn to_md(t: &Transcript, o: &ExportOptions) -> String {
    let mut out = format!("# {}\n\n", if t.title.is_empty() { "Transcription" } else { &t.title });
    out.push_str(&format!(
        "- **Source** : `{}`\n- **Durée** : {}\n- **Langue** : {}\n- **Modèle** : {}\n- **Date** : {}\n",
        t.source,
        fmt_clock(t.duration_s),
        t.language,
        t.model,
        t.created_at
    ));
    let spk = t.speakers();
    if !spk.is_empty() {
        out.push_str(&format!("- **Intervenants** : {}\n", spk.join(", ")));
    }
    if let Some(sum) = &t.summary {
        out.push_str("\n## Synthèse\n\n");
        out.push_str(sum.trim());
        out.push('\n');
    }
    out.push_str("\n## Transcription\n\n");
    let mut prev_spk: Option<&str> = None;
    let mut para_open = false;
    for (pause, i) in with_pauses(t, o.pause_marker_s) {
        if let Some(g) = pause {
            out.push_str(&format!("\n\n*{}*\n\n", fmt_pause(g)));
            para_open = false;
            continue;
        }
        let s = &t.segments[i];
        let sp = s.speaker.as_deref();
        if !para_open || sp != prev_spk {
            if para_open {
                out.push_str("\n\n");
            }
            match sp {
                Some(name) => out.push_str(&format!("**[{}] {} :** ", fmt_clock(s.start), name)),
                None => out.push_str(&format!("**[{}]** ", fmt_clock(s.start))),
            }
            para_open = true;
        } else {
            out.push(' ');
        }
        out.push_str(s.text.trim());
        prev_spk = sp;
    }
    out.push('\n');
    out
}

fn csv_field(s: &str) -> String {
    if s.contains([';', '"', '\n', ',']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

pub fn to_csv(t: &Transcript) -> String {
    let mut out = String::from("start;end;speaker;text\n");
    for s in &t.segments {
        out.push_str(&format!(
            "{:.2};{:.2};{};{}\n",
            s.start,
            s.end,
            csv_field(s.speaker.as_deref().unwrap_or("")),
            csv_field(s.text.trim())
        ));
    }
    out
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Document HTML autonome : texte éditable, horodatages cliquables, surlignage pendant la lecture,
/// recherche, vitesse de lecture, export du texte corrigé. Aucune ressource externe.
pub fn to_html(t: &Transcript, o: &ExportOptions, media: Option<&str>) -> String {
    let title = if t.title.is_empty() { "Transcription".to_string() } else { t.title.clone() };
    let mut body = String::new();
    for (pause, i) in with_pauses(t, o.pause_marker_s) {
        if let Some(g) = pause {
            body.push_str(&format!("<p class=\"pause\">{}</p>\n", fmt_pause(g)));
            continue;
        }
        let s = &t.segments[i];
        let spk = s.speaker.as_deref().map(|x| format!("<b class=\"spk\">{}</b> ", html_escape(x))).unwrap_or_default();
        body.push_str(&format!(
            "<p class=\"seg\" data-start=\"{:.2}\" data-end=\"{:.2}\"><a class=\"ts\" href=\"#\">{}</a> {}<span class=\"tx\" contenteditable=\"true\" spellcheck=\"true\">{}</span></p>\n",
            s.start,
            s.end,
            fmt_clock(s.start),
            spk,
            html_escape(s.text.trim())
        ));
    }
    let media_tag = match media {
        Some(m) => {
            let is_video = [".mp4", ".mov", ".m4v", ".webm", ".mkv"].iter().any(|e| m.to_lowercase().ends_with(e));
            let tag = if is_video { "video" } else { "audio" };
            format!("<{tag} id=\"player\" controls preload=\"metadata\" src=\"{}\"></{tag}>", html_escape(m))
        }
        None => "<p class=\"meta\">Média source introuvable : lecture synchronisée désactivée.</p>".into(),
    };
    let summary = t
        .summary
        .as_ref()
        .map(|s| format!("<section class=\"summary\"><h2>Synthèse</h2><pre>{}</pre></section>", html_escape(s)))
        .unwrap_or_default();
    format!(
        r#"<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title_e}</title>
<style>
:root {{ --bg:#fff; --fg:#1d1d1f; --muted:#6e6e73; --hl:#fff3c4; --accent:#0a66c2; --line:#e5e5ea; }}
@media (prefers-color-scheme: dark) {{ :root {{ --bg:#1c1c1e; --fg:#f2f2f7; --muted:#a1a1a6; --hl:#4a3f12; --accent:#64a8ff; --line:#38383a; }} }}
body {{ background:var(--bg); color:var(--fg); font:16px/1.6 -apple-system, system-ui, sans-serif; margin:0; }}
header {{ position:sticky; top:0; background:var(--bg); border-bottom:1px solid var(--line); padding:12px 16px; z-index:1; }}
main {{ max-width:860px; margin:0 auto; padding:16px; }}
h1 {{ font-size:20px; margin:0 0 4px; }}
.meta {{ color:var(--muted); font-size:13px; margin:0; }}
.bar {{ display:flex; gap:8px; flex-wrap:wrap; align-items:center; margin-top:8px; }}
audio, video {{ width:100%; max-height:240px; }}
input, select, button {{ font:inherit; font-size:14px; padding:4px 8px; border:1px solid var(--line); border-radius:6px; background:var(--bg); color:var(--fg); }}
.seg {{ margin:0 0 6px; padding:2px 6px; border-radius:6px; }}
.seg.active {{ background:var(--hl); }}
.seg.hidden {{ display:none; }}
.ts {{ color:var(--muted); font-size:12px; font-variant-numeric:tabular-nums; text-decoration:none; margin-right:4px; }}
.spk {{ color:var(--accent); }}
.pause {{ color:var(--muted); font-style:italic; font-size:13px; }}
.tx:focus {{ outline:1px dashed var(--accent); }}
.summary pre {{ white-space:pre-wrap; font:inherit; }}
</style>
</head>
<body>
<header>
<h1>{title_e}</h1>
<p class="meta">{meta}</p>
{media_tag}
<div class="bar">
<input id="q" type="search" placeholder="Rechercher…">
<label>Vitesse <select id="rate"><option>0.75</option><option selected>1</option><option>1.25</option><option>1.5</option><option>2</option></select></label>
<label><input id="follow" type="checkbox" checked> Suivre la lecture</label>
<button id="dl">Télécharger le texte corrigé</button>
</div>
</header>
<main>
{summary}
{body}
</main>
<script>
const P = document.getElementById('player');
const segs = [...document.querySelectorAll('.seg')];
document.querySelectorAll('.ts').forEach(a => a.addEventListener('click', e => {{
  e.preventDefault(); if (!P) return;
  P.currentTime = parseFloat(a.parentElement.dataset.start); P.play();
}}));
document.addEventListener('keydown', e => {{
  if (e.key === 'Tab' && e.shiftKey && P) {{ e.preventDefault(); P.paused ? P.play() : P.pause(); }}
}});
document.querySelectorAll('.tx').forEach(t => t.addEventListener('focus', () => {{
  if (P && P.paused) P.currentTime = parseFloat(t.parentElement.dataset.start);
}}));
if (P) {{
  document.getElementById('rate').addEventListener('change', e => P.playbackRate = parseFloat(e.target.value));
  let last = null;
  P.addEventListener('timeupdate', () => {{
    const t = P.currentTime;
    const cur = segs.find(s => t >= parseFloat(s.dataset.start) && t < parseFloat(s.dataset.end));
    if (cur && cur !== last) {{
      if (last) last.classList.remove('active');
      cur.classList.add('active'); last = cur;
      if (document.getElementById('follow').checked && document.activeElement.className !== 'tx')
        cur.scrollIntoView({{block:'center', behavior:'smooth'}});
    }}
  }});
}}
document.getElementById('q').addEventListener('input', e => {{
  const q = e.target.value.toLowerCase();
  segs.forEach(s => s.classList.toggle('hidden', q && !s.textContent.toLowerCase().includes(q)));
}});
document.getElementById('dl').addEventListener('click', () => {{
  const txt = segs.map(s => {{
    const spk = s.querySelector('.spk');
    return '[' + s.querySelector('.ts').textContent + '] ' + (spk ? spk.textContent + ' ' : '') + s.querySelector('.tx').innerText.trim();
  }}).join('\n');
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([txt], {{type:'text/plain;charset=utf-8'}}));
  a.download = document.title + '.txt'; a.click();
}});
</script>
</body>
</html>
"#,
        lang = html_escape(&t.language),
        title_e = html_escape(&title),
        meta = html_escape(&format!("{} · {} · {} · {}", fmt_clock(t.duration_s), t.language, t.model, t.created_at)),
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn write_docx(t: &Transcript, path: &Path) -> Result<()> {
    let mut paras = String::new();
    let run = |text: &str, bold: bool, color: Option<&str>, size: Option<u32>| {
        let mut rpr = String::new();
        if bold {
            rpr.push_str("<w:b/>");
        }
        if let Some(c) = color {
            rpr.push_str(&format!("<w:color w:val=\"{c}\"/>"));
        }
        if let Some(sz) = size {
            rpr.push_str(&format!("<w:sz w:val=\"{sz}\"/>"));
        }
        format!("<w:r><w:rPr>{rpr}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>", xml_escape(text))
    };
    let title = if t.title.is_empty() { "Transcription" } else { &t.title };
    paras.push_str(&format!("<w:p>{}</w:p>", run(title, true, None, Some(36))));
    paras.push_str(&format!(
        "<w:p>{}</w:p>",
        run(
            &format!("{} · {} · {} · {}", fmt_clock(t.duration_s), t.language, t.model, t.created_at),
            false,
            Some("808080"),
            Some(18)
        )
    ));
    if let Some(sum) = &t.summary {
        paras.push_str(&format!("<w:p>{}</w:p>", run("Synthèse", true, None, Some(28))));
        for line in sum.lines() {
            paras.push_str(&format!("<w:p>{}</w:p>", run(line, false, None, None)));
        }
    }
    let mut prev_spk: Option<&str> = None;
    let mut cur = String::new();
    let flush = |cur: &mut String, paras: &mut String| {
        if !cur.is_empty() {
            paras.push_str(&format!("<w:p>{cur}</w:p>"));
            cur.clear();
        }
    };
    for s in &t.segments {
        let sp = s.speaker.as_deref();
        if cur.is_empty() || sp != prev_spk {
            flush(&mut cur, &mut paras);
            cur.push_str(&run(&format!("[{}] ", fmt_clock(s.start)), false, Some("808080"), Some(18)));
            if let Some(name) = sp {
                cur.push_str(&run(&format!("{name} : "), true, Some("1F4E79"), None));
            }
        } else {
            cur.push_str(&run(" ", false, None, None));
        }
        cur.push_str(&run(s.text.trim(), false, None, None));
        prev_spk = sp;
    }
    flush(&mut cur, &mut paras);
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{paras}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr></w:body></w:document>"#
    );
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let file = std::fs::File::create(path)?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("[Content_Types].xml", opts)?;
    zip.write_all(content_types.as_bytes())?;
    zip.start_file("_rels/.rels", opts)?;
    zip.write_all(rels.as_bytes())?;
    zip.start_file("word/document.xml", opts)?;
    zip.write_all(document.as_bytes())?;
    zip.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::Segment;

    fn sample() -> Transcript {
        Transcript {
            title: "Test".into(),
            language: "fr".into(),
            duration_s: 10.0,
            segments: vec![
                Segment {
                    start: 0.0,
                    end: 2.5,
                    text: "Bonjour à tous.".into(),
                    speaker: Some("Moi".into()),
                    ..Default::default()
                },
                Segment {
                    start: 6.0,
                    end: 8.0,
                    text: "Salut <b>.".into(),
                    speaker: Some("Interlocuteur".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn srt_vtt() {
        let t = sample();
        let srt = to_srt(&t);
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:02,500\nMoi : Bonjour à tous.\n\n2\n"));
        let vtt = to_vtt(&t);
        assert!(vtt.contains("00:00:06.000 --> 00:00:08.000\n<v Interlocuteur>Salut <b>."));
    }

    #[test]
    fn txt_pauses_and_html_escape() {
        let t = sample();
        let o = ExportOptions { pause_marker_s: 2.0, ..Default::default() };
        let txt = to_txt(&t, &o);
        assert!(txt.contains("(pause 3,5 s)"));
        let html = to_html(&t, &o, None);
        assert!(html.contains("Salut &lt;b&gt;."));
        assert_eq!(t.text(), "Moi : Bonjour à tous.\n\nInterlocuteur : Salut <b>.");
    }

    #[test]
    fn formats_parsing() {
        assert_eq!(parse_formats(&["txt,srt".into(), "markdown".into()]).unwrap(), vec!["txt", "srt", "md"]);
        assert!(parse_formats(&["pdf".into()]).is_err());
    }
}
