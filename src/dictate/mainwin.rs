//! Fenêtre principale de l'app (« Ouvrir vocscript », « Réglages… ⌘, ») : une vraie fenêtre
//! macOS (Dock, ⌘-Tab, ⌘W, menus Édition pour copier-coller) qui affiche le hub intégré
//! (statistiques, transcriptions, dictionnaire, réglages, modèles, autorisations).
//!
//! Le démon reste une app « accessoire » (sans icône dans le Dock) tant que la fenêtre est
//! fermée : la dictée ne doit jamais voler le focus. À l'ouverture, l'app passe en mode normal
//! le temps que la fenêtre est affichée, puis revient en accessoire à la fermeture.

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event_loop::EventLoopWindowTarget;
use tao::window::{Window, WindowBuilder, WindowId};
use wry::{WebView, WebViewBuilder};

pub struct MainWindow {
    window: Window,
    view: WebView,
}

impl MainWindow {
    /// `url` : adresse du hub intégré (avec la clé du lancement) ; `page` : route à afficher
    /// (« reglages », « bienvenue »…) ; `on_msg` : messages de la page (`window.ipc.postMessage`).
    pub fn new<T: 'static>(
        elwt: &EventLoopWindowTarget<T>,
        url: &str,
        page: &str,
        on_msg: impl Fn(String) + 'static,
    ) -> Result<Self> {
        let mut b = WindowBuilder::new()
            .with_title("vocscript")
            .with_inner_size(LogicalSize::new(1040.0, 700.0))
            .with_min_inner_size(LogicalSize::new(760.0, 520.0))
            .with_visible(false);
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::WindowBuilderExtMacOS;
            // Barre de titre fondue dans le contenu, façon Réglages Système.
            b = b.with_titlebar_transparent(true).with_fullsize_content_view(true).with_title_hidden(true);
        }
        let window = b.build(elwt).context("fenêtre principale")?;
        let full = if page.is_empty() { url.to_string() } else { format!("{url}#{page}") };
        let view = WebViewBuilder::new()
            .with_url(full)
            .with_accept_first_mouse(true)
            .with_ipc_handler(move |req| on_msg(req.body().clone()))
            // Les liens externes (licence, page du projet) s'ouvrent dans le navigateur.
            .with_navigation_handler(|u| {
                if u.starts_with("http://127.0.0.1:") || u.starts_with("about:") {
                    true
                } else {
                    if u.starts_with("https://") {
                        let _ = std::process::Command::new("open").arg(&u).spawn();
                    }
                    false
                }
            })
            .build(&window)
            .context("vue de la fenêtre principale")?;
        window.set_visible(true);
        let w = Self { window, view };
        Ok(w)
    }

    /// Déplacement de la fenêtre par la page (barre latérale, barre du haut).
    pub fn drag(&self) {
        let _ = self.window.drag_window();
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Ramène la fenêtre au premier plan et affiche `page` (route du hub) si elle est donnée.
    pub fn show(&self, page: &str) {
        if !page.is_empty() {
            let _ = self.view.evaluate_script(&format!("location.hash = {}", js_str(page)));
        }
        self.window.set_visible(true);
        self.window.set_minimized(false);
        self.window.set_focus();
    }

    /// Appelle `vsNative.<fun>(arg)` dans la page ; `arg` : JSON.
    pub fn call(&self, fun: &str, arg: &serde_json::Value) {
        let _ = self.view.evaluate_script(&format!("window.vsNative && vsNative.{fun}({arg})"));
    }
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Passe l'app en mode normal (icône du Dock, menus, focus) ou la ramène en accessoire.
pub fn set_regular<T: 'static>(elwt: &EventLoopWindowTarget<T>, regular: bool) {
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopWindowTargetExtMacOS};
        elwt.set_activation_policy_at_runtime(if regular {
            ActivationPolicy::Regular
        } else {
            ActivationPolicy::Accessory
        });
        if regular {
            activate();
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (elwt, regular);
}

/// Met l'app au premier plan (macOS 14 : `activate`, sinon `activateIgnoringOtherApps:`).
#[cfg(target_os = "macos")]
fn activate() {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool, Sel};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::MainThreadMarker;
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let obj: &AnyObject = &app;
    let ok: Bool = unsafe { msg_send![obj, respondsToSelector: Sel::register(c"activate")] };
    if ok.as_bool() {
        let _: () = unsafe { msg_send![obj, activate] };
    } else {
        let _: () = unsafe { msg_send![obj, activateIgnoringOtherApps: Bool::YES] };
    }
}

/// Barre de menus de l'app (visible quand la fenêtre est au premier plan). Le menu Édition est
/// indispensable : sans lui, ⌘C / ⌘V / ⌘A ne marchent pas dans les champs de la fenêtre.
pub struct AppMenu {
    _menu: tray_icon::menu::Menu,
    pub about: tray_icon::menu::MenuId,
    pub settings: tray_icon::menu::MenuId,
    pub updates: tray_icon::menu::MenuId,
    pub close: tray_icon::menu::MenuId,
    pub quit: tray_icon::menu::MenuId,
}

impl AppMenu {
    pub fn install() -> Result<Self> {
        use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
        use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
        let cmd = |c: Code| Some(Accelerator::new(Modifiers::META, c));
        let menu = Menu::new();
        let app = Submenu::new("vocscript", true);
        let about = MenuItem::new("À propos de vocscript", true, None);
        let settings = MenuItem::new("Réglages…", true, cmd(Code::Comma));
        let updates = MenuItem::new("Rechercher les mises à jour…", true, None);
        // Quitter passe par le démon (dépôt de la conversation écoutée), pas par NSApp terminate.
        let quit = MenuItem::new("Quitter vocscript", true, cmd(Code::KeyQ));
        app.append_items(&[
            &about,
            &PredefinedMenuItem::separator(),
            &settings,
            &updates,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &PredefinedMenuItem::separator(),
            &quit,
        ])?;
        let edit = Submenu::new("Édition", true);
        edit.append_items(&[
            &PredefinedMenuItem::undo(None),
            &PredefinedMenuItem::redo(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(None),
            &PredefinedMenuItem::copy(None),
            &PredefinedMenuItem::paste(None),
            &PredefinedMenuItem::select_all(None),
        ])?;
        let window = Submenu::new("Fenêtre", true);
        let close = MenuItem::new("Fermer", true, cmd(Code::KeyW));
        window.append_items(&[&PredefinedMenuItem::minimize(None), &PredefinedMenuItem::fullscreen(None), &close])?;
        menu.append_items(&[&app, &edit, &window])?;
        #[cfg(target_os = "macos")]
        menu.init_for_nsapp();
        Ok(Self {
            about: about.id().clone(),
            settings: settings.id().clone(),
            updates: updates.id().clone(),
            close: close.id().clone(),
            quit: quit.id().clone(),
            _menu: menu,
        })
    }
}

/// Alerte native bloquante (erreur qui empêche l'app de démarrer) : sans elle, un lancement
/// depuis le Finder qui échoue ne montre rien du tout.
pub fn fatal_alert(title: &str, msg: &str) {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        use objc2_foundation::{MainThreadMarker, NSString};
        let Some(mtm) = MainThreadMarker::new() else { return };
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        activate();
        let Some(cls) = AnyClass::get(c"NSAlert") else { return };
        unsafe {
            let alert: *mut AnyObject = msg_send![cls, new];
            if alert.is_null() {
                return;
            }
            let t = NSString::from_str(title);
            let m = NSString::from_str(msg);
            let _: () = msg_send![alert, setMessageText: &*t];
            let _: () = msg_send![alert, setInformativeText: &*m];
            let _: isize = msg_send![alert, runModal];
            let _: () = msg_send![alert, release];
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (title, msg);
}

/// Application au premier plan (pid), relevée avant d'ouvrir la fenêtre.
pub fn frontmost_pid() -> Option<i32> {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        let ws: *mut AnyObject = msg_send![AnyClass::get(c"NSWorkspace")?, sharedWorkspace];
        let app: *mut AnyObject = msg_send![ws, frontmostApplication];
        if app.is_null() {
            return None;
        }
        let pid: i32 = msg_send![app, processIdentifier];
        return (pid != std::process::id() as i32).then_some(pid);
    }
    #[allow(unreachable_code)]
    None
}

/// Rend le premier plan à l'application `pid` (fermeture de la fenêtre) : sans cela, la
/// dictée suivante collerait dans une app qui n'a plus de fenêtre.
pub fn activate_pid(pid: i32) {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject, Bool};
        let Some(cls) = AnyClass::get(c"NSRunningApplication") else { return };
        let app: *mut AnyObject = msg_send![cls, runningApplicationWithProcessIdentifier: pid];
        if !app.is_null() {
            let _: Bool = msg_send![app, activateWithOptions: 0usize];
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = pid;
}
