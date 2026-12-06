//! Historique local (SQLite + recherche plein texte FTS5) : dictées et transcriptions.

use crate::asr::Transcript;
use crate::config::{self, History};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

pub struct Store {
    conn: Connection,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Dictation {
    pub id: i64,
    pub created_at: String,
    pub app: String,
    pub profile: String,
    pub raw_text: String,
    pub final_text: String,
    pub duration_ms: i64,
    pub latency_ms: i64,
    pub model: String,
    pub language: String,
    pub audio_path: String,
    pub llm: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TranscriptRow {
    pub id: i64,
    pub created_at: String,
    pub title: String,
    pub source: String,
    pub duration_s: f64,
    pub language: String,
    pub snippet: String,
}

/// Transcription complète sans ses segments (hub : statistiques, listes, recherche de mots).
#[derive(Debug, Clone)]
pub struct TranscriptText {
    pub id: i64,
    pub created_at: String,
    pub title: String,
    pub source: String,
    pub duration_s: f64,
    pub text: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Stats {
    pub dictations: i64,
    pub words: i64,
    pub audio_minutes: f64,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    pub transcripts: i64,
    pub transcribed_hours: f64,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS dictations(
  id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, app TEXT, profile TEXT,
  raw_text TEXT, final_text TEXT, duration_ms INTEGER, latency_ms INTEGER,
  model TEXT, language TEXT, audio_path TEXT, llm INTEGER DEFAULT 0);
CREATE VIRTUAL TABLE IF NOT EXISTS dictations_fts USING fts5(
  final_text, raw_text, content='dictations', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
CREATE TRIGGER IF NOT EXISTS dictations_ai AFTER INSERT ON dictations BEGIN
  INSERT INTO dictations_fts(rowid, final_text, raw_text) VALUES (new.id, new.final_text, new.raw_text); END;
CREATE TRIGGER IF NOT EXISTS dictations_ad AFTER DELETE ON dictations BEGIN
  INSERT INTO dictations_fts(dictations_fts, rowid, final_text, raw_text) VALUES('delete', old.id, old.final_text, old.raw_text); END;

CREATE TABLE IF NOT EXISTS transcripts(
  id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, title TEXT, source TEXT, language TEXT,
  duration_s REAL, model TEXT, text TEXT, json TEXT);
CREATE VIRTUAL TABLE IF NOT EXISTS transcripts_fts USING fts5(
  title, text, content='transcripts', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
CREATE TRIGGER IF NOT EXISTS transcripts_ai AFTER INSERT ON transcripts BEGIN
  INSERT INTO transcripts_fts(rowid, title, text) VALUES (new.id, new.title, new.text); END;
CREATE TRIGGER IF NOT EXISTS transcripts_ad AFTER DELETE ON transcripts BEGIN
  INSERT INTO transcripts_fts(transcripts_fts, rowid, title, text) VALUES('delete', old.id, old.title, old.text); END;
CREATE TRIGGER IF NOT EXISTS transcripts_au AFTER UPDATE ON transcripts BEGIN
  INSERT INTO transcripts_fts(transcripts_fts, rowid, title, text) VALUES('delete', old.id, old.title, old.text);
  INSERT INTO transcripts_fts(rowid, title, text) VALUES (new.id, new.title, new.text); END;
"#;

pub fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Transforme une saisie libre en requête FTS5 sûre (chaque mot entre guillemets, ET implicite).
fn fts_query(q: &str) -> String {
    q.split_whitespace()
        .map(|w| {
            let w = w.replace('"', "");
            if let Some(p) = w.strip_suffix('*') { format!("\"{p}\"*") } else { format!("\"{w}\"") }
        })
        .filter(|w| w != "\"\"")
        .collect::<Vec<_>>()
        .join(" ")
}

impl Store {
    pub fn open() -> Result<Self> {
        let p = config::db_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let conn = Connection::open(&p).with_context(|| format!("ouverture de {}", p.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    pub fn insert_dictation(&self, d: &Dictation) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO dictations(created_at, app, profile, raw_text, final_text, duration_ms, latency_ms, model, language, audio_path, llm)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                if d.created_at.is_empty() { now() } else { d.created_at.clone() },
                d.app, d.profile, d.raw_text, d.final_text, d.duration_ms, d.latency_ms, d.model, d.language, d.audio_path, d.llm as i64
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    fn row_to_dictation(r: &rusqlite::Row) -> rusqlite::Result<Dictation> {
        Ok(Dictation {
            id: r.get(0)?,
            created_at: r.get(1)?,
            app: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            profile: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            raw_text: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            final_text: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
            duration_ms: r.get::<_, Option<i64>>(6)?.unwrap_or_default(),
            latency_ms: r.get::<_, Option<i64>>(7)?.unwrap_or_default(),
            model: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
            language: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
            audio_path: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            llm: r.get::<_, Option<i64>>(11)?.unwrap_or_default() != 0,
        })
    }

    const DCOLS: &'static str = "d.id, d.created_at, d.app, d.profile, d.raw_text, d.final_text, d.duration_ms, d.latency_ms, d.model, d.language, d.audio_path, d.llm";

    pub fn dictations(&self, q: Option<&str>, limit: usize) -> Result<Vec<Dictation>> {
        let rows = match q.map(fts_query).filter(|q| !q.is_empty()) {
            Some(fq) => {
                let mut st = self.conn.prepare(&format!(
                    "SELECT {} FROM dictations_fts f JOIN dictations d ON d.id = f.rowid WHERE dictations_fts MATCH ?1 ORDER BY d.id DESC LIMIT ?2",
                    Self::DCOLS
                ))?;
                st.query_map(params![fq, limit as i64], Self::row_to_dictation)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => {
                let mut st = self
                    .conn
                    .prepare(&format!("SELECT {} FROM dictations d ORDER BY d.id DESC LIMIT ?1", Self::DCOLS))?;
                st.query_map(params![limit as i64], Self::row_to_dictation)?.collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        Ok(rows)
    }

    pub fn dictation(&self, id: i64) -> Result<Option<Dictation>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM dictations d WHERE d.id = ?1", Self::DCOLS),
                params![id],
                Self::row_to_dictation,
            )
            .optional()?)
    }

    pub fn insert_transcript(&self, t: &Transcript) -> Result<i64> {
        let json = serde_json::to_string(t)?;
        self.conn.execute(
            "INSERT INTO transcripts(created_at, title, source, language, duration_s, model, text, json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                if t.created_at.is_empty() { now() } else { t.created_at.clone() },
                t.title, t.source, t.language, t.duration_s, t.model, t.text(), json
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        // l'identifiant est aussi stocké dans le JSON
        let mut t2 = t.clone();
        t2.id = Some(id);
        self.conn
            .execute("UPDATE transcripts SET json = ?1 WHERE id = ?2", params![serde_json::to_string(&t2)?, id])?;
        Ok(id)
    }

    pub fn update_transcript(&self, t: &Transcript) -> Result<()> {
        let id = t.id.context("transcription sans identifiant")?;
        self.conn.execute(
            "UPDATE transcripts SET title = ?1, text = ?2, json = ?3 WHERE id = ?4",
            params![t.title, t.text(), serde_json::to_string(t)?, id],
        )?;
        Ok(())
    }

    pub fn transcripts(&self, q: Option<&str>, limit: usize) -> Result<Vec<TranscriptRow>> {
        let map = |r: &rusqlite::Row| -> rusqlite::Result<TranscriptRow> {
            Ok(TranscriptRow {
                id: r.get(0)?,
                created_at: r.get(1)?,
                title: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                source: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                duration_s: r.get::<_, Option<f64>>(4)?.unwrap_or_default(),
                language: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                snippet: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            })
        };
        let rows = match q.map(fts_query).filter(|q| !q.is_empty()) {
            Some(fq) => {
                let mut st = self.conn.prepare(
                    "SELECT t.id, t.created_at, t.title, t.source, t.duration_s, t.language,
                            snippet(transcripts_fts, 1, '[', ']', '…', 14)
                     FROM transcripts_fts JOIN transcripts t ON t.id = transcripts_fts.rowid
                     WHERE transcripts_fts MATCH ?1 ORDER BY rank LIMIT ?2",
                )?;
                st.query_map(params![fq, limit as i64], map)?.collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => {
                let mut st = self.conn.prepare(
                    "SELECT id, created_at, title, source, duration_s, language, substr(text, 1, 120) FROM transcripts ORDER BY id DESC LIMIT ?1",
                )?;
                st.query_map(params![limit as i64], map)?.collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        Ok(rows)
    }

    /// Toutes les transcriptions (texte entier), de la plus récente à la plus ancienne.
    pub fn transcripts_all(&self) -> Result<Vec<TranscriptText>> {
        let mut st = self.conn.prepare(
            "SELECT id, created_at, title, source, duration_s, text, json_extract(json, '$.summary')
             FROM transcripts ORDER BY id DESC",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(TranscriptText {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    title: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    source: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    duration_s: r.get::<_, Option<f64>>(4)?.unwrap_or_default(),
                    text: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    summary: r.get::<_, Option<String>>(6)?.filter(|s| !s.trim().is_empty()),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn transcript(&self, id: i64) -> Result<Option<Transcript>> {
        let json: Option<String> =
            self.conn.query_row("SELECT json FROM transcripts WHERE id = ?1", params![id], |r| r.get(0)).optional()?;
        match json {
            Some(j) => {
                let mut t: Transcript = serde_json::from_str(&j)?;
                t.id = Some(id);
                Ok(Some(t))
            }
            None => Ok(None),
        }
    }

    pub fn delete_transcript(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM transcripts WHERE id = ?1", params![id])? > 0)
    }

    pub fn delete_dictation(&self, id: i64) -> Result<bool> {
        if let Some(d) = self.dictation(id)?
            && !d.audio_path.is_empty()
        {
            let _ = std::fs::remove_file(&d.audio_path);
        }
        Ok(self.conn.execute("DELETE FROM dictations WHERE id = ?1", params![id])? > 0)
    }

    /// Applique la politique de conservation. Renvoie (dictées supprimées, fichiers audio supprimés).
    pub fn purge(&self, h: &History) -> Result<(usize, usize)> {
        let mut removed_rows = 0;
        let mut removed_audio = 0;
        if h.audio_retention_days > 0 {
            let cutoff = (chrono::Local::now() - chrono::Duration::days(h.audio_retention_days as i64))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            let mut st = self
                .conn
                .prepare("SELECT id, audio_path FROM dictations WHERE audio_path != '' AND created_at < ?1")?;
            let rows: Vec<(i64, String)> =
                st.query_map(params![cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            for (id, p) in rows {
                if std::fs::remove_file(&p).is_ok() {
                    removed_audio += 1;
                }
                self.conn.execute("UPDATE dictations SET audio_path = '' WHERE id = ?1", params![id])?;
            }
        }
        if h.retention_days > 0 {
            let cutoff = (chrono::Local::now() - chrono::Duration::days(h.retention_days as i64))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            removed_rows = self.conn.execute("DELETE FROM dictations WHERE created_at < ?1", params![cutoff])?;
        }
        Ok((removed_rows, removed_audio))
    }

    pub fn stats(&self) -> Result<Stats> {
        let (n, ms): (i64, Option<i64>) =
            self.conn
                .query_row("SELECT count(*), sum(duration_ms) FROM dictations", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut st = self.conn.prepare("SELECT final_text, latency_ms FROM dictations")?;
        let mut words = 0i64;
        let mut lat: Vec<f64> = Vec::new();
        for row in st.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)))? {
            let (t, l) = row?;
            words += t.unwrap_or_default().split_whitespace().count() as i64;
            if let Some(l) = l.filter(|l| *l > 0) {
                lat.push(l as f64);
            }
        }
        lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let (tn, th): (i64, Option<f64>) =
            self.conn
                .query_row("SELECT count(*), sum(duration_s) FROM transcripts", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(Stats {
            dictations: n,
            words,
            audio_minutes: ms.unwrap_or(0) as f64 / 60_000.0,
            latency_p50_ms: crate::text::wer::percentile(&lat, 50.0),
            latency_p95_ms: crate::text::wer::percentile(&lat, 95.0),
            transcripts: tn,
            transcribed_hours: th.unwrap_or(0.0) / 3600.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fts_query_is_safe() {
        assert_eq!(fts_query("kerberoasting AND \"x"), "\"kerberoasting\" \"AND\" \"x\"");
        assert_eq!(fts_query("blood*"), "\"blood\"*");
    }
}
