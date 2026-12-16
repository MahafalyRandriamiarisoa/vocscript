//! État du système vu par l'app, pour la fenêtre principale (assistant de premier lancement,
//! page Autorisations) : micro, Accessibilité, surveillance de l'entrée, touche Globe, lancement
//! à l'ouverture de session. Lu dans le processus de l'app elle-même : les autorisations de
//! macOS dépendent du processus qui les demande.

use serde_json::{Value, json};

/// Libellé d'une autorisation : « granted », « denied », « undetermined », « restricted ».
#[cfg(target_os = "macos")]
pub fn mic_status() -> &'static str {
    use objc2::msg_send;
    use objc2::runtime::AnyClass;
    use objc2_foundation::NSString;
    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {}
    let Some(cls) = AnyClass::get(c"AVCaptureDevice") else { return "undetermined" };
    // AVMediaTypeAudio vaut « soun ».
    let media = NSString::from_str("soun");
    let st: isize = unsafe { msg_send![cls, authorizationStatusForMediaType: &*media] };
    match st {
        3 => "granted",
        2 => "denied",
        1 => "restricted",
        _ => "undetermined",
    }
}

#[cfg(not(target_os = "macos"))]
pub fn mic_status() -> &'static str {
    "granted"
}

/// Déclenche la demande d'accès au micro de macOS en ouvrant brièvement l'entrée par défaut
/// (dans un fil : la demande attend la réponse de l'utilisateur).
pub fn request_mic() {
    std::thread::spawn(|| {
        // l'ouverture du flux (Recorder) fait apparaître la demande ; on le referme aussitôt
        if let Ok(r) = crate::audio::capture::Recorder::start("") {
            std::thread::sleep(std::time::Duration::from_millis(800));
            drop(r);
        }
    });
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const std::ffi::c_void) -> u8;
}
#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

/// Demande l'Accessibilité : macOS ajoute vocscript à la liste (désactivé) et propose d'ouvrir
/// les réglages.
pub fn request_accessibility() {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_foundation::NSString;
        let (Some(dict), Some(num)) = (AnyClass::get(c"NSDictionary"), AnyClass::get(c"NSNumber")) else { return };
        let yes: *mut AnyObject = msg_send![num, numberWithBool: true];
        let key = NSString::from_str("AXTrustedCheckOptionPrompt");
        let d: *mut AnyObject = msg_send![dict, dictionaryWithObject: yes, forKey: &*key];
        AXIsProcessTrustedWithOptions(d as *const _);
    }
}

pub fn input_monitoring() -> bool {
    #[cfg(target_os = "macos")]
    return unsafe { CGPreflightListenEventAccess() };
    #[cfg(not(target_os = "macos"))]
    true
}

pub fn request_input_monitoring() {
    #[cfg(target_os = "macos")]
    unsafe {
        CGRequestListenEventAccess();
    }
}

/// Ouvre un panneau de Réglages Système (liste fermée : jamais une URL venue de la page).
pub fn open_pane(which: &str) {
    let url = match which {
        "mic" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
        "ax" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        "input" => "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
        "keyboard" => "x-apple.systempreferences:com.apple.Keyboard-Settings.extension",
        "login" => "x-apple.systempreferences:com.apple.LoginItems-Settings.extension",
        _ => return,
    };
    let _ = std::process::Command::new("open").arg(url).spawn();
}

// --- lancement à l'ouverture de session --------------------------------------------

pub const LOGIN_AGENT: &str = crate::config::BUNDLE_ID;

fn agent_path() -> std::path::PathBuf {
    crate::config::expand_tilde(&format!("~/Library/LaunchAgents/{LOGIN_AGENT}.plist"))
}

pub fn login_enabled() -> bool {
    agent_path().is_file()
}

/// Active ou retire le lancement à l'ouverture de session. Le LaunchAgent est seulement écrit :
/// launchd le prend en compte à la prochaine connexion (le charger tout de suite lancerait une
/// seconde instance). Rien n'est fait sans une action explicite de l'utilisateur.
pub fn set_login(on: bool) -> anyhow::Result<()> {
    let path = agent_path();
    if !on {
        if path.is_file() {
            std::fs::remove_file(&path)?;
        }
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    if !exe.to_string_lossy().contains(".app/Contents/MacOS/") {
        anyhow::bail!("disponible seulement pour l'application installée (vocscript.app)");
    }
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LOGIN_AGENT}</string>
  <key>ProgramArguments</key><array><string>{}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#,
        esc(&exe.display().to_string())
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, plist)?;
    Ok(())
}

// --- état complet -------------------------------------------------------------------

fn ram_gb() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut v: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let name = c"hw.memsize";
        let r = unsafe {
            libc::sysctlbyname(name.as_ptr(), &mut v as *mut u64 as *mut _, &mut len, std::ptr::null_mut(), 0)
        };
        if r == 0 {
            return v / (1 << 30);
        }
    }
    0
}

/// Modèle conseillé pour cette machine (la mémoire compte plus que la puce).
pub fn recommended_model() -> &'static str {
    if ram_gb() >= 12 || ram_gb() == 0 { "large-v3-turbo-q5_0" } else { "small-q5_1" }
}

/// Instantané envoyé à la page (`vsNative.state`).
pub fn state(
    trigger_label: Option<&str>,
    setup_needed: bool,
    ready: bool,
    model: &str,
    relaunch_wait: Option<&str>,
    update_available: Option<&str>,
) -> Value {
    let globe = super::keytap::globe_key_usage();
    let ax = super::accessibility_trusted();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "mic": mic_status(),
        "ax": ax,
        "input": input_monitoring() || ax,
        "globe": {
            "ok": globe == Some(0) || trigger_label != Some("Fn"),
            "label": super::keytap::globe_usage_label(globe),
            "uses_fn": trigger_label == Some("Fn"),
        },
        "trigger": trigger_label,
        "setup_needed": setup_needed,
        "ready": ready,
        "model": model,
        "recommended": recommended_model(),
        "ram_gb": ram_gb(),
        "login": login_enabled(),
        "app": std::env::current_exe().map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/")).unwrap_or(false),
        "relaunch_pending": relaunch_wait.is_some(),
        // relance différée par "listen" (conversation écoutée pas encore déposée) ou "busy"
        // (dictée, enregistrement, transcription)
        "relaunch_wait": relaunch_wait,
        // recherche automatique : version plus récente trouvée ; version déjà installée par ce
        // processus, qui s'ouvrira à la relance
        "update_available": update_available,
        "update_installed": crate::update::installed(),
    })
}
