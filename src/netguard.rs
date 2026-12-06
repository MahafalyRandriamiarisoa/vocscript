//! Mode strictement local : seuls les hôtes de bouclage sont autorisés.

use anyhow::{Result, bail};
use std::net::IpAddr;

pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next()?.to_string()
    } else {
        authority.split(':').next()?.to_string()
    };
    Some(host.to_lowercase())
}

pub fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// Refuse une URL non locale lorsque `local_only` est actif.
pub fn check_url(url: &str, local_only: bool) -> Result<()> {
    if !local_only {
        return Ok(());
    }
    match host_of(url) {
        Some(h) if is_loopback_host(&h) => Ok(()),
        Some(h) => bail!(
            "mode local strict : connexion vers « {h} » refusée. Utilisez un service local \
(Ollama, LM Studio...) ou désactivez general.local_only dans la configuration."
        ),
        None => bail!("URL invalide : {url}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_detection() {
        assert!(check_url("http://127.0.0.1:11434/v1", true).is_ok());
        assert!(check_url("http://localhost:1234/v1", true).is_ok());
        assert!(check_url("http://[::1]:8080/x", true).is_ok());
        assert!(check_url("https://api.openai.com/v1", true).is_err());
        assert!(check_url("http://127.0.0.1.evil.com/v1", true).is_err());
        assert!(check_url("http://user@evil.com/", true).is_err());
        assert!(check_url("http://localhost@evil.com/", true).is_err());
        assert!(check_url("https://api.openai.com/v1", false).is_ok());
    }
}
