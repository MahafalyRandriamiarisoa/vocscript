//! Écoute bas niveau du clavier (CGEventTap) pour utiliser Fn — ou une touche modificatrice
//! seule (⌥ droite, ⌘ droite…) — comme déclencheur de dictée, à la manière de Willow Voice.
//!
//! Les événements sont analysés dans un thread dédié (boucle CFRunLoop propre) et remontés
//! sous forme de [`KeyEvent`]. Seul l'espace pressé pendant que Fn est maintenue peut être
//! intercepté (raccourci Fn+Espace de la fenêtre de dictée) ; tout le reste est laissé passer.

use anyhow::{Result, bail};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEvent {
    /// La touche de déclenchement vient d'être enfoncée, à l'instant indiqué (heure de
    /// l'événement clavier, pas de son traitement).
    TriggerDown(Instant),
    /// La touche de déclenchement vient d'être relâchée, à l'instant indiqué.
    TriggerUp(Instant),
    /// Autre touche (ou modificateur) pressée pendant que la touche de déclenchement est maintenue.
    Combo { keycode: u16, modifier: bool },
    /// Fn+Espace (si activé) : l'espace est intercepté et n'atteint pas l'application.
    SpaceCombo,
}

/// Touche de déclenchement : code virtuel macOS et masque du drapeau correspondant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerKey {
    pub keycode: u16,
    pub flag: u64,
    pub label: &'static str,
}

pub const KEY_SPACE: u16 = 49;

impl TriggerKey {
    pub fn parse(s: &str) -> Result<Option<Self>> {
        let k = |keycode, flag, label| Ok(Some(Self { keycode, flag, label }));
        match s.trim().to_lowercase().replace(['-', ' '], "_").as_str() {
            "" | "none" | "aucune" | "off" => Ok(None),
            "fn" | "globe" | "🌐" => k(63, 0x0080_0000, "Fn"),
            "right_option" | "right_alt" | "ropt" => k(61, 0x0000_0040, "⌥ droite"),
            "right_command" | "right_cmd" | "rcmd" => k(54, 0x0000_0010, "⌘ droite"),
            "right_control" | "right_ctrl" | "rctrl" => k(62, 0x0000_2000, "⌃ droite"),
            "right_shift" | "rshift" => k(60, 0x0000_0004, "⇧ droite"),
            other => bail!(
                "touche de déclenchement inconnue : « {other} » (fn, right_option, right_command, right_control, right_shift, none)"
            ),
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{KEY_SPACE, KeyEvent, TriggerKey};
    use anyhow::{Result, anyhow};
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
    use std::time::{Duration, Instant};

    type CGEventRef = *mut c_void;
    type CFMachPortRef = *mut c_void;
    type TapCallback = extern "C" fn(*mut c_void, u32, CGEventRef, *mut c_void) -> CGEventRef;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: TapCallback,
            user_info: *mut c_void,
        ) -> CFMachPortRef;
        fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
        fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
        fn CGEventGetFlags(event: CGEventRef) -> u64;
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
        fn CGEventGetTimestamp(event: CGEventRef) -> u64;
        fn CGPreflightListenEventAccess() -> bool;
        fn CGRequestListenEventAccess() -> bool;
    }

    #[repr(C)]
    struct MachTimebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut MachTimebase) -> i32;
    }

    /// Unité de l'horodatage des événements (la documentation dit nanosecondes ; selon le Mac,
    /// ce sont des unités de `mach_absolute_time`) : 0 inconnue, 1 unités mach, 2 nanosecondes.
    static TS_UNIT: AtomicU8 = AtomicU8::new(0);

    /// Âge d'un événement clavier (horodatage `ts`), en nanosecondes ; None si illisible.
    fn event_age_ns(ts: u64) -> Option<u64> {
        const MAX: u64 = 10_000_000_000; // au-delà de 10 s, l'unité supposée est la mauvaise
        let mut tb = MachTimebase { numer: 1, denom: 1 };
        unsafe { mach_timebase_info(&mut tb) };
        let to_ns = |t: u64| (t as u128 * tb.numer as u128 / tb.denom.max(1) as u128) as u64;
        let ticks = unsafe { mach_absolute_time() };
        let if_ticks = ticks.checked_sub(ts).map(to_ns).filter(|a| *a < MAX);
        let if_ns = to_ns(ticks).checked_sub(ts).filter(|a| *a < MAX);
        match TS_UNIT.load(Ordering::Relaxed) {
            1 => if_ticks,
            2 => if_ns,
            _ => {
                let unit = match (if_ticks, if_ns) {
                    (Some(_), None) => 1,
                    (None, Some(_)) => 2,
                    (Some(_), Some(_)) if tb.numer == tb.denom => 1, // mêmes unités : peu importe
                    _ => return None,
                };
                TS_UNIT.store(unit, Ordering::Relaxed);
                eprintln!(
                    "clavier : horodatage des touches en {}",
                    if unit == 1 { "unités mach" } else { "nanosecondes" }
                );
                if unit == 1 { if_ticks } else { if_ns }
            }
        }
    }

    /// Instant où la touche a bougé : le tap peut être appelé en retard (mémoire saturée),
    /// l'horodatage de l'événement, lui, est celui du clavier.
    fn event_instant(event: CGEventRef) -> Instant {
        let now = Instant::now();
        let age = event_age_ns(unsafe { CGEventGetTimestamp(event) }).unwrap_or(0);
        now.checked_sub(Duration::from_nanos(age)).unwrap_or(now)
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: CFMachPortRef, order: isize) -> *mut c_void;
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRun();
        static kCFRunLoopCommonModes: *const c_void;
    }

    const SESSION_TAP: u32 = 1;
    const HEAD_INSERT: u32 = 0;
    const OPT_DEFAULT: u32 = 0;
    const OPT_LISTEN_ONLY: u32 = 1;
    const KEY_DOWN: u32 = 10;
    const KEY_UP: u32 = 11;
    const FLAGS_CHANGED: u32 = 12;
    const TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
    const TAP_DISABLED_USER: u32 = 0xFFFF_FFFF;
    const FIELD_AUTOREPEAT: u32 = 8;
    const FIELD_KEYCODE: u32 = 9;

    static TAP_PORT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    struct State {
        trigger: TriggerKey,
        popup_combo: bool,
        can_swallow: bool,
        debug: bool,
        down: Cell<bool>,
        swallowing_space: Cell<bool>,
        sink: Box<dyn Fn(KeyEvent)>,
    }

    extern "C" fn callback(_proxy: *mut c_void, etype: u32, event: CGEventRef, user: *mut c_void) -> CGEventRef {
        if etype == TAP_DISABLED_TIMEOUT || etype == TAP_DISABLED_USER {
            let port = TAP_PORT.load(Ordering::Relaxed);
            if !port.is_null() {
                unsafe { CGEventTapEnable(port, true) };
            }
            // des touches ont pu être perdues pendant la coupure
            eprintln!(
                "attention : écoute du clavier coupée par macOS ({}) : réactivée",
                if etype == TAP_DISABLED_TIMEOUT { "réponse trop lente" } else { "action utilisateur" }
            );
            return event;
        }
        if user.is_null() || event.is_null() {
            return event;
        }
        let st = unsafe { &*(user as *const State) };
        let keycode = unsafe { CGEventGetIntegerValueField(event, FIELD_KEYCODE) } as u16;
        let flags = unsafe { CGEventGetFlags(event) };
        // Le drapeau porté par l'événement lui-même fait foi : si la touche n'est plus tenue
        // alors qu'on la croit enfoncée (relâchement manqué), on se resynchronise.
        let held = flags & st.trigger.flag != 0;
        let at = event_instant(event);
        let resync = |st: &State| {
            if st.down.get() && !held {
                st.down.set(false);
                (st.sink)(KeyEvent::TriggerUp(at));
            }
        };
        match etype {
            FLAGS_CHANGED => {
                if st.debug {
                    // modificateurs uniquement : aucune frappe n'est journalisée
                    eprintln!("[tap] modificateur {keycode} flags={flags:#x}");
                }
                if keycode == st.trigger.keycode {
                    if held != st.down.get() {
                        st.down.set(held);
                        (st.sink)(if held { KeyEvent::TriggerDown(at) } else { KeyEvent::TriggerUp(at) });
                    }
                } else {
                    resync(st);
                    if st.down.get() {
                        (st.sink)(KeyEvent::Combo { keycode, modifier: true });
                    }
                }
            }
            KEY_DOWN | KEY_UP => {
                resync(st);
                let repeat = unsafe { CGEventGetIntegerValueField(event, FIELD_AUTOREPEAT) } != 0;
                if keycode == KEY_SPACE && st.popup_combo {
                    if etype == KEY_DOWN {
                        // N'intercepte l'espace que si l'événement porte lui-même le drapeau de la touche.
                        if st.down.get() && held {
                            if !repeat {
                                (st.sink)(KeyEvent::SpaceCombo);
                            }
                            if st.can_swallow {
                                st.swallowing_space.set(true);
                                return std::ptr::null_mut();
                            }
                        } else {
                            st.swallowing_space.set(false);
                        }
                    } else if st.swallowing_space.replace(false) {
                        return std::ptr::null_mut();
                    }
                } else if etype == KEY_DOWN && !repeat && st.down.get() {
                    (st.sink)(KeyEvent::Combo { keycode, modifier: false });
                }
            }
            _ => {}
        }
        event
    }

    /// Autorisation « Surveillance de l'entrée » (ou Accessibilité) déjà accordée ?
    pub fn listen_access() -> bool {
        unsafe { CGPreflightListenEventAccess() }
    }

    /// Filet : macOS coupe l'écoute quand le rappel répond trop lentement (Mac saturé) et le
    /// signale par un événement que le rappel traite. Si cet avis se perd, plus aucune touche
    /// n'arrive et rien ne le dit : on vérifie donc régulièrement. Vrai si l'écoute était
    /// coupée et vient d'être réactivée.
    pub fn reenable_if_disabled() -> bool {
        let port = TAP_PORT.load(Ordering::Relaxed);
        if port.is_null() || unsafe { CGEventTapIsEnabled(port) } {
            return false;
        }
        unsafe { CGEventTapEnable(port, true) };
        true
    }

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn IsSecureEventInputEnabled() -> u8;
    }

    /// « Saisie sécurisée » de macOS active (champ de mot de passe, option « Secure Keyboard
    /// Entry » d'un terminal…) : le système ne transmet alors plus les touches aux écoutes
    /// clavier, donc la touche de déclenchement peut rester sans effet tant qu'elle dure.
    pub fn secure_input() -> bool {
        unsafe { IsSecureEventInputEnabled() != 0 }
    }

    pub fn start(
        trigger: TriggerKey,
        popup_combo: bool,
        sink: impl Fn(KeyEvent) + Send + 'static,
    ) -> Result<std::thread::JoinHandle<()>> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<bool, String>>();
        let handle = std::thread::Builder::new().name("keytap".into()).spawn(move || {
            let mask = (1u64 << KEY_DOWN) | (1u64 << KEY_UP) | (1u64 << FLAGS_CHANGED);
            let mut state = Box::new(State {
                trigger,
                popup_combo,
                can_swallow: true,
                debug: std::env::var_os("VOCSCRIPT_DEBUG_TAP").is_some(),
                down: Cell::new(false),
                swallowing_space: Cell::new(false),
                sink: Box::new(sink),
            });
            let user = &*state as *const State as *mut c_void;
            // Tap actif (nécessite Accessibilité) pour pouvoir absorber Fn+Espace ; sinon écoute seule.
            let mut port = unsafe { CGEventTapCreate(SESSION_TAP, HEAD_INSERT, OPT_DEFAULT, mask, callback, user) };
            if port.is_null() {
                state.can_swallow = false;
                let user = &*state as *const State as *mut c_void;
                port = unsafe { CGEventTapCreate(SESSION_TAP, HEAD_INSERT, OPT_LISTEN_ONLY, mask, callback, user) };
            }
            if port.is_null() {
                unsafe { CGRequestListenEventAccess() };
                let _ = tx.send(Err("écoute du clavier refusée par macOS".into()));
                return;
            }
            TAP_PORT.store(port, Ordering::Relaxed);
            let _ = tx.send(Ok(state.can_swallow));
            unsafe {
                let src = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
                CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
                CGEventTapEnable(port, true);
                CFRunLoopRun();
            }
            drop(state);
        })?;
        match rx.recv() {
            Ok(Ok(swallow)) => {
                if popup_combo && !swallow {
                    eprintln!(
                        "attention : écoute du clavier en lecture seule : Fn+Espace insérera aussi un espace (Accessibilité ?)"
                    );
                }
                Ok(handle)
            }
            Ok(Err(e)) => Err(anyhow!(
                "{e}. Réglages Système > Confidentialité et sécurité > Accessibilité (et Surveillance de l'entrée) : autorisez vocscript ou votre terminal, puis relancez."
            )),
            Err(_) => Err(anyhow!("thread d'écoute du clavier interrompu")),
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{listen_access, reenable_if_disabled, secure_input, start};

#[cfg(not(target_os = "macos"))]
pub fn reenable_if_disabled() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn secure_input() -> bool {
    false
}

/// Application qui tient la saisie sécurisée, d'après le registre d'E/S : (pid, nom du programme).
/// Lance `ioreg` et `ps` : à appeler hors du fil principal.
pub fn secure_input_owner() -> Option<(i32, String)> {
    let out = std::process::Command::new("ioreg").args(["-l", "-w", "0"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let pid = secure_input_pid(&text)?;
    let ps = std::process::Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output().ok()?;
    let path = String::from_utf8_lossy(&ps.stdout).trim().to_string();
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    Some((pid, name))
}

/// Extrait `"kCGSSessionSecureInputPID"=1234` de la sortie d'`ioreg`.
fn secure_input_pid(ioreg: &str) -> Option<i32> {
    let key = "\"kCGSSessionSecureInputPID\"=";
    let rest = &ioreg[ioreg.find(key)? + key.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(not(target_os = "macos"))]
pub fn start(
    _trigger: TriggerKey,
    _popup_combo: bool,
    _sink: impl Fn(KeyEvent) + Send + 'static,
) -> Result<std::thread::JoinHandle<()>> {
    bail!("déclenchement par Fn disponible uniquement sur macOS")
}

#[cfg(not(target_os = "macos"))]
pub fn listen_access() -> bool {
    false
}

/// Réglage macOS « Appuyer sur la touche Globe pour » : 0 = ne rien faire (recommandé avec Fn).
pub fn globe_key_usage() -> Option<i64> {
    let out = std::process::Command::new("defaults")
        .args(["read", "com.apple.HIToolbox", "AppleFnUsageType"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

pub fn globe_usage_label(v: Option<i64>) -> &'static str {
    match v {
        Some(0) => "ne rien faire",
        Some(1) => "changer de source de saisie",
        Some(2) => "afficher les emojis et symboles",
        Some(3) => "lancer la dictée macOS",
        _ => "réglage par défaut de macOS (emojis ou source de saisie)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les sondes de la vérification de santé tournent toutes les 2 s dans le démon : elles
    /// doivent au moins s'exécuter sans erreur ici.
    #[test]
    fn health_probes_run() {
        let _ = secure_input();
        assert!(!reenable_if_disabled(), "aucune écoute n'existe dans ce test");
        // sans saisie sécurisée active, personne ne la tient
        if !secure_input() {
            assert_eq!(secure_input_owner(), None);
        }
    }

    #[test]
    fn secure_input_pid_from_ioreg() {
        let out = r#"    | |   "IOConsoleUsers" = ({"kCGSSessionSecureInputPID"=4211,"kCGSSessionOnConsoleKey"=Yes})"#;
        assert_eq!(secure_input_pid(out), Some(4211));
        assert_eq!(secure_input_pid("rien ici"), None);
    }

    #[test]
    fn parse_trigger() {
        assert_eq!(TriggerKey::parse("fn").unwrap().unwrap().keycode, 63);
        assert_eq!(TriggerKey::parse("Right-Option").unwrap().unwrap().keycode, 61);
        assert!(TriggerKey::parse("").unwrap().is_none());
        assert!(TriggerKey::parse("f13").is_err());
    }
}
