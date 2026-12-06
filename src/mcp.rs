//! Serveur MCP (JSON-RPC 2.0 sur stdio) : transcription locale et recherche dans l'historique
//! depuis Claude Code, Claude Desktop, Codex ou tout client MCP.
//!
//! Exemple (Claude Code) : `claude mcp add vocscript -- /chemin/vers/vocscript mcp`

use crate::asr::whisper::Engine;
use crate::config::{Config, Dictionary};
use crate::{export, pipeline, store, text};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufRead, Write};

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn tools() -> Value {
    json!([
        {
            "name": "transcribe_file",
            "description": "Transcrit localement (whisper.cpp, aucune donnée envoyée) un fichier audio ou vidéo de la machine.",
            "inputSchema": { "type": "object", "required": ["path"], "properties": {
                "path": { "type": "string", "description": "Chemin absolu du fichier (wav, mp3, m4a, mp4, mov, flac, ogg...)" },
                "language": { "type": "string", "description": "Code langue (fr, en...) ou auto" },
                "translate": { "type": "boolean", "description": "Traduire vers l'anglais" },
                "format": { "type": "string", "enum": ["text", "markdown", "json", "srt", "vtt"], "default": "markdown" },
                "channels": { "type": "array", "items": { "type": "string" }, "description": "Noms des intervenants par canal stéréo, ex. [\"Moi\", \"Client\"]" },
                "from": { "type": "string", "description": "Début (ex. 1:30)" },
                "to": { "type": "string", "description": "Fin" },
                "save": { "type": "boolean", "default": true, "description": "Enregistrer dans l'historique" }
            }}
        },
        {
            "name": "search_transcripts",
            "description": "Recherche plein texte dans les transcriptions de l'historique local (réunions, entretiens, fichiers).",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string", "description": "Mots recherchés (vide = plus récentes)" },
                "limit": { "type": "integer", "default": 10 }
            }}
        },
        {
            "name": "get_transcript",
            "description": "Renvoie une transcription de l'historique par identifiant.",
            "inputSchema": { "type": "object", "required": ["id"], "properties": {
                "id": { "type": "integer" },
                "format": { "type": "string", "enum": ["text", "markdown", "json", "srt", "vtt"], "default": "markdown" }
            }}
        },
        {
            "name": "search_dictations",
            "description": "Recherche dans l'historique des dictées vocales.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer", "default": 20 }
            }}
        },
        {
            "name": "clean_text",
            "description": "Applique le post-traitement de dictée (hésitations, commandes vocales, dictionnaire, profil LLM local) à un texte.",
            "inputSchema": { "type": "object", "required": ["text"], "properties": {
                "text": { "type": "string" },
                "profile": { "type": "string", "description": "brut, propre, email, message, prompt, notes..." }
            }}
        },
        {
            "name": "list_models",
            "description": "Liste les modèles Whisper installés et le catalogue.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

struct Server {
    cfg: Config,
    engine: Option<Engine>,
}

fn fmt_alias(f: &str) -> &str {
    match f {
        "text" => "txt",
        "markdown" => "md",
        x => x,
    }
}

impl Server {
    fn engine(&mut self) -> Result<&Engine> {
        if self.engine.is_none() {
            self.engine = Some(crate::load_engine(&self.cfg, None)?);
        }
        Ok(self.engine.as_ref().unwrap())
    }

    fn call(&mut self, name: &str, a: &Value) -> Result<String> {
        let s = |k: &str| a.get(k).and_then(|v| v.as_str()).map(String::from);
        match name {
            "transcribe_file" => {
                let path = crate::config::expand_tilde(&s("path").ok_or_else(|| anyhow!("« path » requis"))?);
                if !path.is_file() {
                    bail!("fichier introuvable : {}", path.display());
                }
                let mut req = pipeline::Request::from_config(&self.cfg);
                if let Some(l) = s("language") {
                    req.language = Config::language_opt(&l);
                }
                req.translate = a.get("translate").and_then(|v| v.as_bool()).unwrap_or(false);
                req.channel_speakers = a
                    .get("channels")
                    .and_then(|v| v.as_array())
                    .map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect());
                req.from = s("from").and_then(|x| crate::asr::parse_ts(&x));
                req.to = s("to").and_then(|x| crate::asr::parse_ts(&x));
                let dict = Dictionary::load().unwrap_or_default();
                let cfg = self.cfg.clone();
                let mut t = pipeline::transcribe_file(self.engine()?, &cfg, &dict, &path, &req, None)?;
                if a.get("save").and_then(|v| v.as_bool()).unwrap_or(true) && cfg.history.enabled {
                    t.id = store::Store::open()?.insert_transcript(&t).ok();
                }
                let fmt = s("format").unwrap_or_else(|| "markdown".into());
                let mut out = export::render(&t, fmt_alias(&fmt), &Default::default())?;
                if let Some(id) = t.id {
                    out.push_str(&format!("\n\n(historique : t{id}, {:.1} s de traitement)", t.processing_s));
                }
                Ok(out)
            }
            "search_transcripts" => {
                let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
                let rows = store::Store::open()?.transcripts(s("query").as_deref(), limit)?;
                if rows.is_empty() {
                    return Ok("Aucun résultat.".into());
                }
                Ok(rows
                    .iter()
                    .map(|r| {
                        format!(
                            "t{} | {} | {} | {} | {}",
                            r.id,
                            r.created_at,
                            r.title,
                            crate::asr::fmt_clock(r.duration_s),
                            r.snippet.replace('\n', " ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "get_transcript" => {
                let id = a.get("id").and_then(|v| v.as_i64()).ok_or_else(|| anyhow!("« id » requis"))?;
                let t = store::Store::open()?.transcript(id)?.ok_or_else(|| anyhow!("t{id} introuvable"))?;
                let fmt = s("format").unwrap_or_else(|| "markdown".into());
                export::render(&t, fmt_alias(&fmt), &Default::default())
            }
            "search_dictations" => {
                let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
                let rows = store::Store::open()?.dictations(s("query").as_deref(), limit)?;
                if rows.is_empty() {
                    return Ok("Aucun résultat.".into());
                }
                Ok(rows
                    .iter()
                    .map(|d| format!("d{} | {} | {} | {}", d.id, d.created_at, d.app, d.final_text))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "clean_text" => {
                let txt = s("text").ok_or_else(|| anyhow!("« text » requis"))?;
                let profile = s("profile").unwrap_or_else(|| self.cfg.dictation.profile.clone());
                let dict = Dictionary::load().unwrap_or_default();
                let p = text::process_dictation(&self.cfg, &dict, &txt, &profile, "", &self.cfg.general.language);
                Ok(match p.llm_error {
                    Some(e) => format!("{}\n\n(LLM indisponible : {e})", p.text),
                    None => p.text,
                })
            }
            "list_models" => {
                let inst = crate::asr::models::installed();
                let mut out = format!("Modèle par défaut : {}\nInstallés :\n", self.cfg.general.model);
                for m in &inst {
                    out.push_str(&format!("- {} ({} Mo)\n", m.name, m.size / 1_000_000));
                }
                out.push_str("Catalogue (vocscript models download <nom>) :\n");
                for m in crate::asr::models::CATALOG {
                    out.push_str(&format!("- {} ({} Mo) : {}\n", m.name, m.size_mb, m.desc));
                }
                Ok(out)
            }
            _ => bail!("outil inconnu : {name}"),
        }
    }

    fn handle(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = id?; // notification : pas de réponse
        let result: Result<Value, (i64, String)> = match method {
            "initialize" => {
                let requested = msg["params"]["protocolVersion"].as_str().unwrap_or("");
                let v = if PROTOCOL_VERSIONS.contains(&requested) { requested } else { PROTOCOL_VERSIONS[1] };
                Ok(json!({
                    "protocolVersion": v,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "vocscript", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Transcription audio/vidéo 100 % locale et recherche dans l'historique des réunions et dictées. Les chemins doivent être absolus."
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("").to_string();
                let args = msg["params"].get("arguments").cloned().unwrap_or(json!({}));
                match self.call(&name, &args) {
                    Ok(t) => Ok(json!({ "content": [{ "type": "text", "text": t }], "isError": false })),
                    Err(e) => Ok(
                        json!({ "content": [{ "type": "text", "text": format!("Erreur : {e:#}") }], "isError": true }),
                    ),
                }
            }
            m => Err((-32601, format!("méthode inconnue : {m}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            }
        })
    }
}

pub fn run(cfg: Config) -> Result<()> {
    let mut srv = Server { cfg, engine: None };
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let r: Vec<Value> = batch.iter().filter_map(|m| srv.handle(m)).collect();
                (!r.is_empty()).then_some(Value::Array(r))
            }
            Ok(msg) => srv.handle(&msg),
            Err(e) => Some(
                json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("JSON invalide : {e}") } }),
            ),
        };
        if let Some(r) = reply {
            writeln!(stdout, "{}", serde_json::to_string(&r)?)?;
            stdout.flush()?;
        }
    }
    Ok(())
}
