pub mod cleanup;
pub mod dictionary;
pub mod llm;
pub mod topic;
pub mod wer;

use crate::config::{Config, Dictionary};

pub struct Processed {
    pub text: String,
    pub llm_used: bool,
    pub llm_error: Option<String>,
}

/// Chaîne de post-traitement d'une dictée :
/// nettoyage déterministe -> dictionnaire -> [LLM du profil -> dictionnaire] -> snippets.
pub fn process_dictation(
    cfg: &Config,
    dict: &Dictionary,
    raw: &str,
    profile_name: &str,
    app_name: &str,
    language: &str,
) -> Processed {
    let fuzzy = cfg.cleanup.fuzzy_vocabulary;
    let thr = cfg.cleanup.fuzzy_threshold;
    let mut t = cleanup::clean(raw, &cfg.cleanup);
    t = dictionary::apply_terms(&t, dict, fuzzy, thr);
    let profile = cfg.profile(profile_name);
    let mut llm_used = false;
    let mut llm_error = None;
    if profile.llm && !t.trim().is_empty() {
        if !cfg.llm.enabled {
            llm_error = Some(format!("le profil « {profile_name} » demande un LLM mais [llm] enabled = false"));
        } else {
            let ctx = llm::RewriteContext { app_name, vocabulary: &dict.vocabulary, language };
            match llm::rewrite(cfg, &profile, &t, &ctx) {
                Ok(x) => {
                    t = dictionary::apply_terms(&x, dict, fuzzy, thr);
                    llm_used = true;
                }
                Err(e) => llm_error = Some(format!("{e:#}")),
            }
        }
    }
    t = dictionary::apply_snippets(&t, dict);
    Processed { text: t, llm_used, llm_error }
}
