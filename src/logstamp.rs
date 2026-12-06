//! Journal horodaté : en mode app (ou service), chaque ligne écrite sur la sortie d'erreur reçoit
//! la date et l'heure avant d'aller dans le fichier journal.
//!
//! Sans heure, une panne est indiagnosticable après coup : impossible de dire quelle version
//! tournait, ni ce qui a précédé un appui resté sans effet. Le descripteur 2 est remplacé par un
//! tube lu par un fil dédié : tous les `eprintln!` existants, et les messages des bibliothèques
//! C (Whisper, CoreAudio), passent par là sans être modifiés.

use std::os::fd::{FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// La sortie d'erreur est un fichier journal (et non un terminal).
static TO_FILE: AtomicBool = AtomicBool::new(false);
/// Le fil du journal a écrit sa dernière ligne.
static DONE: AtomicBool = AtomicBool::new(false);

/// Vrai quand les messages vont dans un fichier : on n'y écrit alors jamais de texte dicté
/// (le journal n'est pas purgé avec l'historique). `VOCSCRIPT_LOG_TEXT=1` le rétablit pour un
/// diagnostic.
/// Journal de l'app : `$VOCSCRIPT_LOG`, sinon ~/Library/Logs/vocscript.log.
pub fn log_path() -> std::path::PathBuf {
    match std::env::var_os("VOCSCRIPT_LOG") {
        Some(p) if !p.is_empty() => std::path::PathBuf::from(p),
        _ => std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/Logs/vocscript.log"),
    }
}

pub fn content_free() -> bool {
    TO_FILE.load(Ordering::Relaxed) && std::env::var_os("VOCSCRIPT_LOG_TEXT").is_none()
}

/// Fait passer la sortie d'erreur par un fil qui date chaque ligne et l'écrit dans `dest`.
pub fn install(dest: std::fs::File) -> std::io::Result<()> {
    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (rd, wr) = (fds[0], fds[1]);
    unsafe {
        // le bout de lecture ne doit pas fuir vers les processus lancés (afplay, osascript, open…)
        libc::fcntl(rd, libc::F_SETFD, libc::FD_CLOEXEC);
        if libc::dup2(wr, 2) < 0 {
            let e = std::io::Error::last_os_error();
            libc::close(rd);
            libc::close(wr);
            return Err(e);
        }
        libc::close(wr);
    }
    std::thread::Builder::new().name("journal".into()).spawn(move || pump(rd, dest))?;
    TO_FILE.store(true, Ordering::Relaxed);
    // `exit()` (fin normale, erreur, sortie de la boucle d'événements) : les dernières lignes
    // encore dans le tube sont écrites avant que le processus ne disparaisse.
    unsafe { libc::atexit(flush_at_exit) };
    Ok(())
}

/// Comme [`install`], vers la sortie d'erreur actuelle (service lancé par launchd, dont le
/// journal est déjà un fichier).
pub fn install_on_stderr() -> std::io::Result<()> {
    let fd = unsafe { libc::dup(2) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    install(unsafe { std::fs::File::from_raw_fd(fd) })
}

fn pump(rd: RawFd, mut dest: std::fs::File) {
    use std::io::Read;
    let mut src = unsafe { std::fs::File::from_raw_fd(rd) };
    let mut buf = [0u8; 8192];
    let mut line: Vec<u8> = Vec::with_capacity(256);
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for &b in &buf[..n] {
            if b == b'\n' {
                write_line(&mut dest, &line);
                line.clear();
            } else {
                line.push(b);
            }
        }
    }
    if !line.is_empty() {
        write_line(&mut dest, &line);
    }
    DONE.store(true, Ordering::SeqCst);
}

fn write_line(dest: &mut std::fs::File, line: &[u8]) {
    use std::io::Write;
    let mut out = stamp(chrono::Local::now()).into_bytes();
    out.extend_from_slice(line);
    out.push(b'\n');
    let _ = dest.write_all(&out); // une seule écriture par ligne : pas de lignes entremêlées
}

fn stamp(now: chrono::DateTime<chrono::Local>) -> String {
    now.format("%Y-%m-%d %H:%M:%S%.3f ").to_string()
}

extern "C" fn flush_at_exit() {
    // Ferme notre bout d'écriture : le fil du journal voit la fin du tube, écrit ce qui reste et
    // le signale. Attente bornée (un processus enfant peut encore tenir le tube ouvert).
    unsafe { libc::close(2) };
    let t0 = Instant::now();
    while !DONE.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn stamp_has_date_time_and_milliseconds() {
        let t = chrono::Local.with_ymd_and_hms(2026, 11, 25, 20, 41, 7).unwrap() + chrono::Duration::milliseconds(42);
        assert_eq!(stamp(t), "2026-11-25 20:41:07.042 ");
    }
}
