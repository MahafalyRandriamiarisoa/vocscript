//! Contexte système : application active, permissions, sons, notifications.

#[derive(Debug, Clone, Default)]
pub struct AppContext {
    pub bundle_id: String,
    pub name: String,
    /// Identifiant du processus (lecture du champ actif après une dictée) ; 0 = inconnu.
    pub pid: i32,
}

#[cfg(target_os = "macos")]
pub fn frontmost_app() -> AppContext {
    use objc2_app_kit::NSWorkspace;
    let ws = NSWorkspace::sharedWorkspace();
    match ws.frontmostApplication() {
        Some(app) => AppContext {
            bundle_id: app.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default(),
            name: app.localizedName().map(|s| s.to_string()).unwrap_or_default(),
            pid: app.processIdentifier(),
        },
        None => AppContext::default(),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn frontmost_app() -> AppContext {
    AppContext::default()
}

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
}

/// Le processus (ou le terminal qui l'héberge) peut-il simuler des frappes ?
pub fn accessibility_trusted() -> bool {
    #[cfg(target_os = "macos")]
    unsafe {
        AXIsProcessTrusted() != 0
    }
    #[cfg(not(target_os = "macos"))]
    true
}

pub fn play(sound: &str) {
    #[cfg(target_os = "macos")]
    {
        let path = format!("/System/Library/Sounds/{sound}.aiff");
        let _ = std::process::Command::new("afplay")
            .args(["-v", "0.35", &path])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = sound;
}

pub fn notify(title: &str, message: &str) {
    #[cfg(target_os = "macos")]
    {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("display notification \"{}\" with title \"{}\"", esc(message), esc(title));
        let _ = std::process::Command::new("osascript")
            .args(["-e", &script])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    eprintln!("{title} : {message}");
}
