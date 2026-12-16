//! Fenêtres flottantes du démon de dictée (WebView système, aucune ressource réseau) :
//! - [`Hud`] : bulle d'état en bas de l'écran pendant une dictée (façon Willow Voice), et
//!   brièvement au démarrage (« prêt »), jamais focalisée, transparente aux clics ;
//! - [`RecPanel`] : panneau du mode Enregistrement façon ChatGPT (Fn+Espace) —
//!   chrono, vu-mètre, transcription en direct, pause, puis compte rendu. C'est un panneau
//!   « non activant » : on continue à travailler dans son application pendant l'enregistrement.
//!   En mode discret, il se réduit à une pastille (chrono, pause, arrêt) et peut être exclu
//!   des partages d'écran.

use anyhow::{Context, Result};
#[cfg(not(target_os = "macos"))]
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event_loop::EventLoopWindowTarget;
#[cfg(not(target_os = "macos"))]
use tao::window::{Window, WindowBuilder};
use wry::{WebView, WebViewBuilder};

const HUD_W: f64 = 460.0;
const HUD_H: f64 = 52.0;
const PANEL_W: f64 = 420.0;
const PANEL_H: f64 = 400.0;
const PILL_W: f64 = 244.0;
const PILL_H: f64 = 34.0;

/// Positionne la fenêtre sur l'écran qui contient le pointeur.
/// `y_frac` : position verticale du haut de la fenêtre (fraction de l'écran) ;
/// une valeur négative place la fenêtre à `-y_frac` points du bas.
#[cfg(not(target_os = "macos"))]
fn place<T>(elwt: &EventLoopWindowTarget<T>, window: &Window, w: f64, h: f64, y_frac: f64) {
    let monitor =
        elwt.cursor_position().ok().and_then(|p| elwt.monitor_from_point(p.x, p.y)).or_else(|| elwt.primary_monitor());
    let Some(m) = monitor else { return };
    let sf = m.scale_factor();
    let (pos, size) = (m.position(), m.size());
    let x = pos.x as f64 + (size.width as f64 - w * sf) / 2.0;
    let y = if y_frac >= 0.0 {
        pos.y as f64 + size.height as f64 * y_frac
    } else {
        pos.y as f64 + size.height as f64 - (h - y_frac) * sf
    };
    window.set_outer_position(PhysicalPosition::new(x, y));
}

/// WebKit ne dessine une page que si la fenêtre est « non occultée » selon macOS. Après une
/// sortie de veille, l'état d'occultation de nos fenêtres flottantes (niveau élevé,
/// transparentes aux clics) peut rester bloqué à « cachée » : la fenêtre s'ouvre mais reste
/// vide, donc invisible (constaté le 17/11 : `order window op: 1` sans « view visibility
/// state changed 0 -> 1 »). On demande à WebKit d'ignorer l'occultation : la page est alors
/// visible dès que la fenêtre l'est. API privée, appelée seulement si elle existe.
#[cfg(target_os = "macos")]
fn ignore_occlusion(view: &WebView) {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool, Sel};
    use wry::WebViewExtMacOS;
    let wk = view.webview();
    let obj: &AnyObject = &wk;
    let sel = Sel::register(c"_setWindowOcclusionDetectionEnabled:");
    let ok: Bool = unsafe { msg_send![obj, respondsToSelector: sel] };
    if ok.as_bool() {
        let _: () = unsafe { msg_send![obj, _setWindowOcclusionDetectionEnabled: Bool::NO] };
    }
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

// ---------------------------------------------------------------------------
// Bulle d'état
// ---------------------------------------------------------------------------

/// Bulle d'état (macOS) : dessinée par AppKit, sans WebKit (voir `hud_native`).
#[cfg(target_os = "macos")]
pub struct Hud {
    panel: panel::Panel,
    inner: super::hud_native::NativeHud,
    pub visible: bool,
    /// Dernier état affiché.
    pub last: (String, String),
}

#[cfg(target_os = "macos")]
impl Hud {
    pub fn new<T: 'static>(_elwt: &EventLoopWindowTarget<T>) -> Result<Self> {
        let panel = panel::Panel::new_hud(HUD_W, HUD_H).context("bulle d'état (thread principal requis)")?;
        let inner =
            super::hud_native::NativeHud::new(panel.panel.clone(), panel.mtm).context("vue de la bulle d'état")?;
        Ok(Self { panel, inner, visible: false, last: (String::new(), String::new()) })
    }

    pub fn with_state<T: 'static>(elwt: &EventLoopWindowTarget<T>, mode: &str, label: &str) -> Result<Self> {
        let mut h = Self::new(elwt)?;
        h.show(elwt, mode, label);
        Ok(h)
    }

    /// `mode` : "hold", "free", "command", "busy", "ok", "warn", "hint" (voir `hud_native::look`).
    pub fn show<T>(&mut self, _elwt: &EventLoopWindowTarget<T>, mode: &str, label: &str) {
        self.inner.state(mode, label);
        self.last = (mode.to_string(), label.to_string());
        if !self.visible {
            self.panel.place_bottom_center(96.0);
            self.panel.show();
            self.visible = true;
        }
    }

    /// Dessin natif : pas de page à contrôler.
    pub fn is_stale(&mut self) -> bool {
        false
    }

    pub fn next_probe(&self) -> Option<std::time::Instant> {
        None
    }

    pub fn level(&mut self, v: f32) {
        if self.visible {
            self.inner.level(v);
        }
    }

    /// Approche de la durée maximale d'une dictée (voir `hud_native::NativeHud::limit`) :
    /// part restante de la fenêtre d'alerte (1 → 0) et dernières secondes ; `None` : rien.
    pub fn limit(&mut self, v: Option<(f64, bool)>) {
        self.inner.limit(v);
    }

    /// Animation (point qui pulse, vague de transcription) ; à appeler aux minuteries.
    pub fn tick(&mut self) {
        if self.visible {
            self.inner.tick();
        }
    }

    pub fn animating(&self) -> bool {
        self.visible && self.inner.animating()
    }

    pub fn hide(&mut self) {
        self.inner.limit(None);
        if self.visible {
            self.panel.hide();
            self.visible = false;
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct Hud {
    window: Window,
    view: WebView,
    pub visible: bool,
    /// Dernier état affiché (pour recréer la bulle à l'identique).
    pub last: (String, String),
    shown_at: Option<std::time::Instant>,
    probe_sent: bool,
    /// Réponse de la page à la question de contrôle : 0 inconnue, 1 visible, 2 cachée,
    /// 3 page pas encore chargée.
    probe: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

/// Délai avant de demander à la page si WebKit la considère visible (WebKit met ~50 ms à
/// propager la visibilité après l'affichage de la fenêtre).
#[cfg(not(target_os = "macos"))]
const HUD_PROBE_DELAY: std::time::Duration = std::time::Duration::from_millis(400);
/// Temps laissé à la page pour se charger (premières secondes après le lancement, Mac chargé).
#[cfg(not(target_os = "macos"))]
const HUD_LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(not(target_os = "macos"))]
impl Hud {
    pub fn new<T: 'static>(elwt: &EventLoopWindowTarget<T>) -> Result<Self> {
        Self::build(elwt, HUD_HTML.to_string())
    }

    /// Bulle neuve affichant d'emblée `mode`/`label` (la page n'est pas encore chargée quand
    /// `show` envoie son script : l'état initial est donc inscrit dans le HTML).
    pub fn with_state<T: 'static>(elwt: &EventLoopWindowTarget<T>, mode: &str, label: &str) -> Result<Self> {
        let init = format!("vs.state({}, {});</script></body>", js_str(mode), js_str(label));
        let mut h = Self::build(elwt, HUD_HTML.replace("</script></body>", &init))?;
        h.show(elwt, mode, label);
        Ok(h)
    }

    #[cfg(not(target_os = "macos"))]
    fn build<T: 'static>(elwt: &EventLoopWindowTarget<T>, html: String) -> Result<Self> {
        let window = WindowBuilder::new()
            .with_title("vocscript")
            .with_inner_size(LogicalSize::new(HUD_W, HUD_H))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_visible(false)
            .with_focused(false)
            .with_focusable(false)
            .with_always_on_top(true)
            .with_visible_on_all_workspaces(true)
            .build(elwt)
            .context("fenêtre d'état")?;
        let view = WebViewBuilder::new()
            .with_html(html)
            .with_transparent(true)
            .with_accept_first_mouse(false)
            .build(&window)
            .context("vue de la bulle d'état")?;
        Ok(Self {
            window,
            view,
            visible: false,
            last: (String::new(), String::new()),
            shown_at: None,
            probe_sent: false,
            probe: Default::default(),
        })
    }

    /// `mode` : "hold", "free", "command", "busy", "ok" (message bref, sans vu-mètre),
    /// "warn" (micro muet, prise ignorée, erreur : pastille orange, sans vu-mètre),
    /// "hint" (rappel discret : pastille grise, sans vu-mètre).
    pub fn show<T>(&mut self, elwt: &EventLoopWindowTarget<T>, mode: &str, label: &str) {
        let _ = self.view.evaluate_script(&format!("vs.state({}, {})", js_str(mode), js_str(label)));
        self.last = (mode.to_string(), label.to_string());
        if !self.visible {
            place(elwt, &self.window, HUD_W, HUD_H, -96.0);
            self.window.set_visible(true);
            self.visible = true;
            self.shown_at = Some(std::time::Instant::now());
            self.probe_sent = false;
            self.probe.store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Contrôle, peu après l'affichage, que WebKit dessine bien la bulle. Renvoie `true` si
    /// la page se croit cachée alors que la fenêtre est affichée : il faut alors la recréer.
    /// À appeler à chaque minuterie ; `next_probe` dit quand rappeler.
    pub fn is_stale(&mut self) -> bool {
        use std::sync::atomic::Ordering;
        let Some(at) = self.shown_at.filter(|_| self.visible) else { return false };
        if !self.probe_sent {
            if at.elapsed() >= HUD_PROBE_DELAY {
                self.probe_sent = true;
                self.send_probe();
            }
            return false;
        }
        match self.probe.load(Ordering::Relaxed) {
            2 => {
                self.shown_at = None;
                true
            }
            // Page pas encore chargée (bulle demandée dans la première seconde du lancement) :
            // l'état envoyé par `show` s'est perdu et la bulle s'affichait vide. On le renvoie
            // jusqu'à ce que la page réponde.
            3 if at.elapsed() < HUD_LOAD_WAIT => {
                self.probe.store(0, Ordering::Relaxed);
                self.send_probe();
                false
            }
            _ => false,
        }
    }

    /// Question de contrôle : la page applique (de nouveau) l'état demandé et dit si WebKit la
    /// considère visible ; « loading » tant que son script n'a pas tourné.
    fn send_probe(&self) {
        use std::sync::atomic::Ordering;
        let (mode, label) = &self.last;
        let js = format!(
            "window.vs ? (vs.state({}, {}), document.visibilityState) : 'loading'",
            js_str(mode),
            js_str(label)
        );
        let probe = self.probe.clone();
        let _ = self.view.evaluate_script_with_callback(&js, move |r| {
            let v = if r.contains("loading") {
                3
            } else if r.contains("hidden") {
                2
            } else {
                1
            };
            probe.store(v, Ordering::Relaxed);
        });
    }

    /// Prochain instant où `is_stale` a besoin d'être rappelée.
    pub fn next_probe(&self) -> Option<std::time::Instant> {
        let at = self.shown_at.filter(|_| self.visible)?;
        if !self.probe_sent {
            Some(at + HUD_PROBE_DELAY)
        } else if matches!(self.probe.load(std::sync::atomic::Ordering::Relaxed), 0 | 3) && at.elapsed() < HUD_LOAD_WAIT
        {
            Some(std::time::Instant::now() + std::time::Duration::from_millis(100))
        } else {
            None
        }
    }

    pub fn level(&mut self, v: f32) {
        if self.visible {
            let _ = self.view.evaluate_script(&format!("vs.level({v:.4})"));
        }
    }

    pub fn tick(&mut self) {}

    /// Bulle web : pas de jauge, le texte du décompte suffit.
    pub fn limit(&mut self, _v: Option<(f64, bool)>) {}

    pub fn animating(&self) -> bool {
        false
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.window.set_visible(false);
            self.visible = false;
            self.shown_at = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Panneau d'enregistrement (NSPanel non activant)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod panel {
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSBackingStoreType, NSColor, NSEvent, NSPanel, NSScreen, NSWindowButton,
        NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask, NSWindowTitleVisibility,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};
    use std::ptr::NonNull;

    pub struct Panel {
        pub panel: Retained<NSPanel>,
        pub mtm: MainThreadMarker,
    }

    impl Panel {
        pub fn new(w: f64, h: f64, hide_from_capture: bool) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            // Titré (peut devenir clé sans sous-classe) mais sans barre visible, et surtout
            // non activant : les clics n'enlèvent pas le premier plan à l'application de l'utilisateur.
            let style = NSWindowStyleMask::Titled
                | NSWindowStyleMask::FullSizeContentView
                | NSWindowStyleMask::NonactivatingPanel;
            let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h));
            let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            panel.setTitlebarAppearsTransparent(true);
            panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            for b in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
                if let Some(btn) = panel.standardWindowButton(b) {
                    btn.setHidden(true);
                }
            }
            panel.setFloatingPanel(true);
            panel.setBecomesKeyOnlyIfNeeded(true);
            panel.setHidesOnDeactivate(false);
            panel.setMovableByWindowBackground(true);
            panel.setLevel(3); // NSFloatingWindowLevel
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            panel.setOpaque(false);
            panel.setBackgroundColor(Some(&NSColor::clearColor()));
            panel.setHasShadow(true);
            if hide_from_capture {
                // Absent des partages d'écran (Zoom, Meet, Teams…) et des captures.
                panel.setSharingType(NSWindowSharingType::None);
            }
            Some(Self { panel, mtm })
        }

        /// Bulle d'état : sans bordure ni ombre, jamais clé, transparente aux clics, au niveau de
        /// la barre d'état (au-dessus des apps, y compris en plein écran).
        pub fn new_hud(w: f64, h: f64) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
            let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h));
            let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            panel.setFloatingPanel(true);
            panel.setBecomesKeyOnlyIfNeeded(true);
            panel.setHidesOnDeactivate(false);
            panel.setLevel(25); // NSStatusWindowLevel
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            panel.setOpaque(false);
            panel.setBackgroundColor(Some(&NSColor::clearColor()));
            panel.setHasShadow(false);
            panel.setIgnoresMouseEvents(true);
            Some(Self { panel, mtm })
        }

        /// Centrée en bas de l'écran qui contient le pointeur, à `bottom` points du bas.
        pub fn place_bottom_center(&self, bottom: f64) {
            let w = self.panel.frame().size.width;
            let mouse = NSEvent::mouseLocation();
            let screens = NSScreen::screens(self.mtm);
            let inside = |r: NSRect| {
                mouse.x >= r.origin.x
                    && mouse.x <= r.origin.x + r.size.width
                    && mouse.y >= r.origin.y
                    && mouse.y <= r.origin.y + r.size.height
            };
            let screen = screens.iter().find(|s| inside(s.frame())).or_else(|| screens.firstObject());
            if let Some(s) = screen {
                let f = s.frame();
                self.panel.setFrameOrigin(NSPoint::new(f.origin.x + (f.size.width - w) / 2.0, f.origin.y + bottom));
            }
        }

        /// Nouvelle taille de contenu ; le coin haut droit reste en place, sans sortir de l'écran.
        pub fn resize(&self, w: f64, h: f64) {
            let f = self.panel.frame();
            let (right, top) = (f.origin.x + f.size.width, f.origin.y + f.size.height);
            self.panel.setContentSize(NSSize::new(w, h));
            let n = self.panel.frame().size;
            let (mut x, mut y) = (right - n.width, top);
            if let Some(s) = self.panel.screen() {
                let vf = s.visibleFrame();
                x = x.clamp(vf.origin.x, (vf.origin.x + vf.size.width - n.width).max(vf.origin.x));
                y = y.clamp(vf.origin.y + n.height, vf.origin.y + vf.size.height);
            }
            self.panel.setFrameTopLeftPoint(NSPoint::new(x, y));
        }

        pub fn set_shadow(&self, on: bool) {
            self.panel.setHasShadow(on);
            self.panel.invalidateShadow();
        }

        /// En haut à droite de l'écran qui contient le pointeur, sous la barre des menus.
        pub fn place_top_right(&self) {
            let w = self.panel.frame().size.width;
            let mouse = NSEvent::mouseLocation();
            let screens = NSScreen::screens(self.mtm);
            let inside = |r: NSRect| {
                mouse.x >= r.origin.x
                    && mouse.x <= r.origin.x + r.size.width
                    && mouse.y >= r.origin.y
                    && mouse.y <= r.origin.y + r.size.height
            };
            let screen = screens.iter().find(|s| inside(s.frame())).or_else(|| screens.firstObject());
            if let Some(s) = screen {
                let vf = s.visibleFrame();
                let p = NSPoint::new(vf.origin.x + vf.size.width - w - 14.0, vf.origin.y + vf.size.height - 10.0);
                self.panel.setFrameTopLeftPoint(p);
            }
        }

        pub fn show(&self) {
            self.panel.orderFrontRegardless();
            self.panel.invalidateShadow();
        }

        pub fn hide(&self) {
            self.panel.orderOut(None);
        }

        pub fn drag(&self) {
            if let Some(ev) = NSApplication::sharedApplication(self.mtm).currentEvent() {
                self.panel.performWindowDragWithEvent(&ev);
            }
        }
    }

    impl HasWindowHandle for Panel {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let view = self.panel.contentView().ok_or(HandleError::Unavailable)?;
            let ptr = NonNull::from(&*view).cast();
            let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(ptr));
            Ok(unsafe { WindowHandle::borrow_raw(raw) })
        }
    }
}

pub struct RecPanel {
    #[cfg(target_os = "macos")]
    panel: panel::Panel,
    view: WebView,
    pub visible: bool,
    /// Pastille (mode discret) plutôt que panneau complet.
    pub compact: bool,
}

impl RecPanel {
    /// `on_msg` reçoit les messages JSON envoyés par la page (`window.ipc.postMessage`).
    #[cfg(target_os = "macos")]
    pub fn new(on_msg: impl Fn(String) + 'static, hide_from_capture: bool) -> Result<Self> {
        let panel = panel::Panel::new(PANEL_W, PANEL_H, hide_from_capture)
            .context("panneau d'enregistrement (thread principal requis)")?;
        let view = WebViewBuilder::new()
            .with_html(REC_HTML)
            .with_transparent(true)
            .with_accept_first_mouse(true)
            .with_ipc_handler(move |req| on_msg(req.body().clone()))
            .build(&panel)
            .context("vue du panneau d'enregistrement")?;
        ignore_occlusion(&view);
        Ok(Self { panel, view, visible: false, compact: false })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn new(_on_msg: impl Fn(String) + 'static, _hide_from_capture: bool) -> Result<Self> {
        anyhow::bail!("mode Enregistrement : macOS uniquement")
    }

    fn size(&self) -> (f64, f64) {
        if self.compact { (PILL_W, PILL_H) } else { (PANEL_W, PANEL_H) }
    }

    /// Bascule pastille / panneau complet (le coin haut droit reste en place).
    pub fn set_compact(&mut self, compact: bool) {
        if compact == self.compact {
            return;
        }
        self.compact = compact;
        #[cfg(target_os = "macos")]
        {
            let (w, h) = self.size();
            self.panel.resize(w, h);
        }
        self.call("layout", &[js_str(if compact { "pill" } else { "full" })]);
    }

    /// Ombre recalculée une fois la nouvelle mise en page dessinée (message `shadow` de la page).
    pub fn refresh_shadow(&self) {
        #[cfg(target_os = "macos")]
        self.panel.set_shadow(true);
    }

    pub fn show(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if !self.visible {
                let (w, h) = self.size();
                self.panel.resize(w, h);
                self.panel.place_top_right();
            }
            self.panel.show();
        }
        self.visible = true;
    }

    pub fn hide(&mut self) {
        #[cfg(target_os = "macos")]
        self.panel.hide();
        self.visible = false;
    }

    pub fn drag(&self) {
        #[cfg(target_os = "macos")]
        self.panel.drag();
    }

    /// Appelle `vs.<fun>(args…)` dans la page ; `args` : arguments JS déjà encodés.
    pub fn call(&self, fun: &str, args: &[String]) {
        let _ = self.view.evaluate_script(&format!("vs.{fun}({})", args.join(",")));
    }

    pub fn arg(s: &str) -> String {
        js_str(s)
    }
}

#[cfg(not(target_os = "macos"))]
const HUD_HTML: &str = r#"<!doctype html>
<html><head><meta charset="utf-8">
<style>
:root { --bg: rgba(24,24,27,.92); --fg: #f4f4f5; --muted: rgba(244,244,245,.72); --rec: #ff453a; --busy: #ffd60a; --cmd: #64d2ff; --ok: #30d158; --warn: #ff9f0a; }
@media (prefers-color-scheme: light) { :root { --bg: rgba(250,250,250,.95); --fg: #18181b; --muted: rgba(24,24,27,.62); } }
html, body { margin: 0; height: 100%; background: transparent; overflow: hidden; cursor: default;
  -webkit-user-select: none; font: 500 13px -apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif; }
.pill { position: absolute; left: 50%; top: 50%; transform: translate(-50%, -50%); height: 36px; box-sizing: border-box;
  display: flex; align-items: center; gap: 10px; padding: 0 14px 0 12px; border-radius: 999px; background: var(--bg);
  color: var(--fg); border: 1px solid rgba(127,127,127,.22); box-shadow: 0 2px 6px rgba(0,0,0,.22); white-space: nowrap;
  max-width: calc(100% - 10px); }
.dot { width: 8px; height: 8px; border-radius: 50%; background: var(--rec); flex: none; animation: pulse 1.3s ease-in-out infinite; }
.cmd .dot { background: var(--cmd); }
.busy .dot { background: var(--busy); animation: none; }
.ok .dot { background: var(--ok); animation: none; } .ok .bars { display: none; }
.warn .dot { background: var(--warn); animation: none; } .warn .bars { display: none; } .warn .lbl { color: var(--fg); }
.hint .dot { background: var(--muted); animation: none; } .hint .bars { display: none; }
@keyframes pulse { 50% { opacity: .35; } }
.bars { display: flex; align-items: center; gap: 3px; height: 22px; }
.bars i { display: block; width: 3px; height: 3px; border-radius: 2px; background: var(--fg); transition: height 70ms linear; }
.busy .bars i { animation: wave 1s ease-in-out infinite; }
@keyframes wave { 0%, 100% { height: 3px; } 50% { height: 12px; } }
.lbl { color: var(--muted); overflow: hidden; text-overflow: ellipsis; min-width: 0; }
</style></head>
<body><div class="pill" id="p"><span class="dot"></span><span class="bars" id="b"></span><span class="lbl" id="l"></span></div>
<script>
const B = document.getElementById('b'), P = document.getElementById('p'), L = document.getElementById('l');
const N = 11, shape = [];
for (let i = 0; i < N; i++) { const e = document.createElement('i'); e.style.animationDelay = (i * 70) + 'ms'; B.appendChild(e);
  const d = Math.abs(i - (N - 1) / 2) / ((N - 1) / 2); shape.push(1 - 0.6 * d * d); }
let smooth = 0, t = 0;
window.vs = {
  state(mode, label) {
    P.className = 'pill ' + ({ busy: 'busy', command: 'cmd', ok: 'ok', warn: 'warn', hint: 'hint' }[mode] || '');
    L.textContent = label;
    if (mode === 'busy') for (const e of B.children) e.style.height = '';
  },
  level(v) {
    if (['busy', 'ok', 'warn', 'hint'].some((c) => P.classList.contains(c))) return;
    smooth = Math.max(v, smooth * 0.7); t += 1;
    const a = Math.min(1, Math.sqrt(smooth * 9));
    [...B.children].forEach((e, i) => {
      const j = 0.75 + 0.25 * Math.sin(t * 0.9 + i * 1.7);
      e.style.height = (3 + 19 * a * shape[i] * j).toFixed(1) + 'px';
    });
  },
};
</script></body></html>"#;

const REC_HTML: &str = r#"<!doctype html>
<html><head><meta charset="utf-8">
<style>
:root { --bg: #1f1f22; --panel: #2a2a2e; --fg: #f4f4f5; --muted: #a1a1aa;
  --line: #3a3a3f; --accent: #0a84ff; --rec: #ff453a; --busy: #ffd60a; --ok: #30d158; --warn: #ff9f0a; }
@media (prefers-color-scheme: light) { :root { --bg: #fbfbfc; --panel: #f1f1f3; --fg: #18181b;
  --muted: #71717a; --line: #e2e2e6; --accent: #007aff; --busy: #c98a00; --ok: #1f9d47; --warn: #c76a00; } }
* { box-sizing: border-box; }
html, body { margin: 0; height: 100%; background: transparent; overflow: hidden; cursor: default; color: var(--fg);
  font: 13px -apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif; -webkit-user-select: none; }
svg { width: 14px; height: 14px; fill: currentColor; display: block; }
.card { position: absolute; inset: 0; border-radius: 12px; background: var(--bg); display: flex; flex-direction: column;
  padding: 12px 14px; gap: 10px; }
body.l-pill .card { display: none; }
.top { display: flex; align-items: center; gap: 9px; min-height: 22px; }
.rec { width: 18px; height: 18px; border-radius: 50%; border: 2px solid var(--rec); display: grid; place-items: center; flex: none; }
.rec::after { content: ""; width: 8px; height: 8px; border-radius: 50%; background: var(--rec); animation: pulse 1.3s ease-in-out infinite; }
.s-paused .rec::after { animation: none; opacity: .4; }
.s-busy .rec { border-color: var(--busy); } .s-busy .rec::after { background: var(--busy); }
.s-done .rec, .s-error .rec { border-color: var(--ok); } .s-done .rec::after { background: var(--ok); animation: none; }
.s-error .rec { border-color: var(--rec); } .s-error .rec::after { animation: none; }
@keyframes pulse { 50% { opacity: .3; } }
.title { font-weight: 600; font-size: 14px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.spacer { flex: 1; }
.timer { color: var(--muted); font-variant-numeric: tabular-nums; }
.x { border: 0; background: transparent; color: var(--muted); cursor: pointer; padding: 2px; border-radius: 5px; }
.x:hover { color: var(--fg); background: var(--panel); }
.wave { display: flex; align-items: center; gap: 2px; height: 28px; }
.wave i { display: block; flex: 1; min-width: 2px; height: 2px; border-radius: 2px; background: var(--fg); opacity: .75; transition: height 60ms linear; }
.s-paused .wave i { opacity: .3; }
.s-busy .wave i { animation: wave 1.1s ease-in-out infinite; }
@keyframes wave { 0%, 100% { height: 2px; } 50% { height: 10px; } }
.s-done .wave, .s-error .wave { display: none; }
.tabs { display: none; gap: 4px; }
.s-done .tabs { display: flex; }
.tab { border: 1px solid var(--line); background: transparent; color: var(--muted); border-radius: 7px; padding: 3px 9px; font: 500 12px -apple-system, system-ui; cursor: pointer; }
.tab.on { background: var(--panel); color: var(--fg); }
.body { flex: 1; overflow-y: auto; border-radius: 9px; background: var(--panel); border: 1px solid var(--line); padding: 9px 11px;
  font-size: 13px; line-height: 1.5; -webkit-user-select: text; cursor: text; }
.body:empty::before { content: attr(data-empty); color: var(--muted); }
.line { margin: 0 0 6px; } .line b { color: var(--muted); font-weight: 500; font-variant-numeric: tabular-nums; margin-right: 6px; }
.body h3 { font-size: 13px; margin: 10px 0 4px; } .body h3:first-child { margin-top: 0; }
.body ul { margin: 2px 0 6px; padding-left: 18px; } .body p { margin: 0 0 6px; }
.bar { display: flex; align-items: center; gap: 6px; }
.hint { color: var(--muted); font-size: 11.5px; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
button.b { border: 1px solid var(--line); background: var(--panel); color: var(--fg); border-radius: 8px; padding: 5px 10px;
  font: 500 12.5px -apple-system, system-ui, sans-serif; cursor: pointer; white-space: nowrap;
  display: inline-flex; align-items: center; gap: 5px; }
button.b svg { width: 12px; height: 12px; }
button.b.primary { background: var(--accent); border-color: var(--accent); color: #fff; }
button.b.danger { background: var(--rec); border-color: var(--rec); color: #fff; }
.confirm { display: none; align-items: center; gap: 6px; } .asking .confirm { display: flex; } .asking .normal { display: none; }
.prog { height: 3px; border-radius: 2px; background: var(--line); overflow: hidden; display: none; }
.s-busy .prog { display: block; } .prog i { display: block; height: 100%; width: 0; background: var(--busy); transition: width .3s; }

/* Pastille (mode discret) */
.pill { position: absolute; inset: 0; border-radius: 17px; background: var(--bg); border: 1px solid var(--line);
  display: none; align-items: center; gap: 7px; padding: 0 4px 0 12px; }
body.l-pill .pill { display: flex; }
.pdot { width: 9px; height: 9px; border-radius: 50%; background: var(--rec); flex: none; animation: pulse 1.3s ease-in-out infinite; }
.pill.s-paused .pdot { animation: none; opacity: .4; }
.pill.s-busy .pdot { background: var(--busy); animation: pulse 0.9s ease-in-out infinite; }
.pill.s-done .pdot { background: var(--ok); animation: none; }
.pill.s-error .pdot { animation: none; }
.ptime { font-weight: 600; font-size: 12.5px; font-variant-numeric: tabular-nums; flex: none; }
.pmeter { display: flex; align-items: center; gap: 2px; height: 16px; flex: none; }
.pmeter i { display: block; width: 3px; height: 2px; border-radius: 2px; background: var(--fg); opacity: .7; transition: height 60ms linear; }
.plabel { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); font-size: 12px; }
.pill.s-done .plabel { color: var(--fg); cursor: pointer; }
.pb { width: 24px; height: 24px; border-radius: 12px; border: 0; background: transparent; color: var(--fg); padding: 0;
  display: grid; place-items: center; cursor: pointer; flex: none; }
.pb:hover { background: var(--panel); }
.pb.stop { color: var(--rec); }
.pill:not(.s-rec):not(.s-paused) .only-rec { display: none; }
.pill:not(.s-done):not(.s-error) .only-done { display: none; }
.pill:not(.s-rec):not(.s-paused):not(.s-busy) .only-live { display: none; }
.pill:not(.s-busy):not(.s-done) .only-kept { display: none; }
.pill:not(.s-busy) .only-busy { display: none; }
/* Micro muet ou débranché pendant l'enregistrement : orange, et le motif à la place du vu-mètre. */
.micoff .hint { color: var(--warn); }
.micoff .rec { border-color: var(--warn); } .micoff .rec::after { background: var(--warn); animation: none; }
.micoff .wave i { opacity: .25; }
.pill.micoff .pdot { background: var(--warn); animation: none; }
.pill.micoff .ptime, .pill.micoff .plabel { color: var(--warn); }
.pill.micoff .pmeter { display: none; }
.pb.del:hover { color: var(--rec); }
#pnodel { display: none; }
/* Confirmation : la poubelle ne bouge pas (un second clic au même endroit confirme). */
.pill.asking .pb { display: none; } .pill.asking #pdel, .pill.asking #pnodel, .pill.asking #pexp { display: grid; }
.pill.asking #pexp { visibility: hidden; pointer-events: none; }
.pill.asking #pdel { background: var(--rec); color: #fff; }
.pill.asking .plabel { color: var(--rec); }
.pill.s-deleted .pdot { background: var(--muted); animation: none; } .pill.s-deleted .pb { display: none; }
.card:not(.s-rec):not(.s-paused):not(.s-busy) .only-live { display: none; }
.s-deleted .rec { border-color: var(--muted); } .s-deleted .rec::after { background: var(--muted); animation: none; }
.s-deleted .wave, .s-deleted .prog { display: none; }
button.b.icon { padding: 5px 7px; color: var(--muted); } button.b.icon:hover { color: var(--rec); }
.pill.s-paused .pmeter { display: none; }
</style></head>
<body class="l-full">
<div class="card s-rec" id="card">
  <div class="top" id="drag">
    <span class="rec"></span><span class="title" id="title">Enregistrement</span>
    <span class="spacer"></span><span class="timer" id="timer">0:00</span>
    <button class="x only-live" id="hide" title="Masquer (l'enregistrement continue ; Fn+Espace pour réafficher)"><svg viewBox="0 0 16 16"><path d="M1.6 8s2.4-4.3 6.4-4.3S14.4 8 14.4 8s-2.4 4.3-6.4 4.3S1.6 8 1.6 8z" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="8" cy="8" r="1.7"/><path d="M2.8 13.2 13.2 2.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg></button>
    <button class="x" id="min" title="Réduire en pastille"><svg viewBox="0 0 16 16"><path d="M3.5 8h9" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/></svg></button>
    <button class="x" id="x" title="Fermer"><svg viewBox="0 0 16 16"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/></svg></button>
  </div>
  <div class="wave" id="wave"></div>
  <div class="prog"><i id="prog"></i></div>
  <div class="tabs"><button class="tab on" id="t-sum">Compte rendu</button><button class="tab" id="t-txt">Transcription</button></div>
  <div class="body" id="body" data-empty="La transcription apparaît ici pendant que vous parlez…"></div>
  <div class="bar normal" id="bar"></div>
  <div class="bar confirm"><span class="hint" id="ask">Supprimer cet enregistrement ?</span>
    <button class="b" id="keep">Continuer</button><button class="b danger" id="del">Supprimer</button></div>
</div>
<div class="pill s-rec" id="pill">
  <span class="pdot"></span>
  <span class="ptime only-rec" id="ptime">0:00</span>
  <span class="pmeter only-rec" id="pmeter"><i></i><i></i><i></i><i></i><i></i></span>
  <span class="plabel" id="plabel"></span>
  <button class="pb only-rec" id="ppause" title="Pause"></button>
  <button class="pb stop only-rec" id="pstop" title="Terminer"><svg viewBox="0 0 16 16"><rect x="4" y="4" width="8" height="8" rx="1.5"/></svg></button>
  <button class="pb only-busy" id="pnew" title="Nouvel enregistrement (celui-ci continue d'être transcrit en arrière-plan)"><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="5.6" fill="none" stroke="currentColor" stroke-width="1.5"/><circle cx="8" cy="8" r="2.7"/></svg></button>
  <button class="pb del only-kept" id="pdel" title="Supprimer cet enregistrement (essai)"><svg viewBox="0 0 16 16"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.6 4.5l.6 8.1c.05.75.6 1.4 1.35 1.4h2.9c.75 0 1.3-.65 1.35-1.4l.6-8.1" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg></button>
  <button class="pb" id="pnodel" title="Garder"><svg viewBox="0 0 16 16"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/></svg></button>
  <button class="pb only-live" id="phide" title="Masquer (l'enregistrement continue ; Fn+Espace pour réafficher)"><svg viewBox="0 0 16 16"><path d="M1.6 8s2.4-4.3 6.4-4.3S14.4 8 14.4 8s-2.4 4.3-6.4 4.3S1.6 8 1.6 8z" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="8" cy="8" r="1.7"/><path d="M2.8 13.2 13.2 2.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg></button>
  <button class="pb" id="pexp" title="Agrandir"><svg viewBox="0 0 16 16"><path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5 9.2 6.8M2.5 13.5l4.3-4.3" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg></button>
  <button class="pb only-done" id="pclose" title="Fermer"><svg viewBox="0 0 16 16"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/></svg></button>
</div>
<script>
const $ = (id) => document.getElementById(id);
const card = $('card'), body = $('body'), wave = $('wave'), bar = $('bar'), pill = $('pill'), plabel = $('plabel');
const send = (cmd, extra) => window.ipc.postMessage(JSON.stringify(Object.assign({ cmd }, extra || {})));
const NB = 48; for (let i = 0; i < NB; i++) { const e = document.createElement('i'); e.style.animationDelay = (i * 25) + 'ms'; wave.appendChild(e); }
const bars = [...wave.children], hist = new Array(NB).fill(0);
const pbars = [...$('pmeter').children], pshape = [0.55, 0.85, 1, 0.85, 0.55];
const ICON_PAUSE = '<svg viewBox="0 0 16 16"><rect x="4" y="3" width="3" height="10" rx="1"/><rect x="9" y="3" width="3" height="10" rx="1"/></svg>';
const ICON_PLAY = '<svg viewBox="0 0 16 16"><path d="M5 3.2v9.6l7.6-4.8z"/></svg>';
const ICON_STOP = '<svg viewBox="0 0 16 16"><rect x="4" y="4" width="8" height="8" rx="1.5"/></svg>';
const ICON_TRASH = '<svg viewBox="0 0 16 16"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.6 4.5l.6 8.1c.05.75.6 1.4 1.35 1.4h2.9c.75 0 1.3-.65 1.35-1.4l.6-8.1" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>';
let askCmd = 'cancel', askTimer = null;
function ask(text, keep, cmd) { $('ask').textContent = text; $('keep').textContent = keep; askCmd = cmd; card.classList.add('asking'); }
function pillAsk(on) {
  clearTimeout(askTimer); pill.classList.toggle('asking', on);
  if (on) { pill.dataset.label = plabel.textContent; plabel.textContent = 'Supprimer l\'essai ?';
    askTimer = setTimeout(() => pillAsk(false), 5000); }
  else if (pill.dataset.label !== undefined) { plabel.textContent = pill.dataset.label; delete pill.dataset.label; }
}
// Texte de la pastille : pendant la question « Supprimer l'essai ? », on met seulement de côté
// le texte à remettre ensuite (la progression ne doit pas effacer la question).
function setPillLabel(t) { if (pill.classList.contains('asking')) pill.dataset.label = t; else plabel.textContent = t; }
let mode = 'rec', layout = 'full', trig = 'Fn+Espace', acc = 0, since = 0, tick = null, result = null, tab = 'sum';
// Enregistrements précédents encore en traitement ; motif quand le micro ne livre rien.
let pend = 0, micMsg = '';
let psmooth = 0, pt = 0, autohide = null;

function fmt(s) { s = Math.max(0, Math.floor(s)); const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
  return (h ? h + ':' + String(m).padStart(2, '0') : m) + ':' + String(s % 60).padStart(2, '0'); }
function elapsed() { return acc + (since ? (Date.now() - since) / 1000 : 0); }
function showTime(s) { $('timer').textContent = $('ptime').textContent = fmt(s); }
function esc(s) { return s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]); }
function md(src) {
  let out = '', list = false;
  for (const raw of src.split('\n')) {
    const l = raw.trim();
    const inline = (t) => esc(t).replace(/\*\*(.+?)\*\*/g, '<b>$1</b>');
    if (/^[-*•]\s+/.test(l)) { if (!list) { out += '<ul>'; list = true; } out += '<li>' + inline(l.replace(/^[-*•]\s+/, '')) + '</li>'; continue; }
    if (list) { out += '</ul>'; list = false; }
    if (/^#{1,6}\s+/.test(l)) out += '<h3>' + inline(l.replace(/^#{1,6}\s+/, '')) + '</h3>';
    else if (l) out += '<p>' + inline(l) + '</p>';
  }
  return out + (list ? '</ul>' : '');
}
function buttons(list) {
  bar.innerHTML = '';
  const h = document.createElement('span'); h.className = 'hint'; h.id = 'hint'; bar.appendChild(h);
  for (const [label, cmd, cls, icon] of list) {
    const b = document.createElement('button'); b.className = 'b ' + (cls || '');
    if (icon) b.innerHTML = icon;
    b.appendChild(document.createTextNode(label));
    b.onclick = () => action(cmd); bar.appendChild(b);
  }
}
// Ligne d'aide pendant l'enregistrement : le micro muet d'abord, sinon le raccourci et, s'il y
// en a, les enregistrements précédents encore en transcription.
function recHint() {
  const live = mode === 'rec' || mode === 'paused';
  const off = live && !!micMsg;
  card.classList.toggle('micoff', off); pill.classList.toggle('micoff', off);
  if (!live) return;
  // Textes courts (la ligne est étroite) ; le détail est dans l'infobulle.
  const before = pend ? ' · ' + pend + (pend > 1 ? ' précédents en cours' : ' précédent en cours') : '';
  const beforeLong = pend ? (pend > 1 ? pend + ' enregistrements précédents sont' : 'L\'enregistrement précédent est') + ' encore en cours de transcription' : '';
  const h = $('hint'); if (h) { h.textContent = off ? 'Micro muet : aucun son reçu' : trig + ' : terminer' + before; h.title = off ? micMsg : beforeLong; }
  if (mode === 'rec') { plabel.textContent = off ? 'muet' : ''; plabel.title = off ? micMsg : beforeLong; }
}
function stopAutohide() { clearTimeout(autohide); autohide = null; }
function armAutohide() {
  stopAutohide();
  autohide = setTimeout(() => { if (layout === 'pill' && mode === 'done') send('close'); }, 30000);
}
function setMode(m, title, plab) {
  // Question « Supprimer ? » ouverte quand la transcription se termine (busy → done) : la
  // suppression reste possible, donc la question reste posée. Sinon le clic de confirmation
  // tombait sur la poubelle désarmée (pastille) ou sur « Nouveau » (panneau).
  const keep = (mode === 'busy' || mode === 'done') && (m === 'busy' || m === 'done');
  const pillWasAsking = keep && pill.classList.contains('asking');
  const cardWasAsking = keep && card.classList.contains('asking') && askCmd === 'delete';
  clearTimeout(askTimer); delete pill.dataset.label; // l'ancien texte ne doit pas revenir
  mode = m; card.className = 'card s-' + m; pill.className = 'pill s-' + m; $('title').textContent = title;
  plabel.textContent = plab || ''; plabel.title = '';
  $('ppause').innerHTML = m === 'paused' ? ICON_PLAY : ICON_PAUSE;
  $('ppause').title = m === 'paused' ? 'Reprendre' : 'Pause';
  if (m !== 'done') stopAutohide();
  if (m === 'rec' || m === 'paused') {
    buttons([[m === 'paused' ? 'Reprendre' : 'Pause', m === 'paused' ? 'resume' : 'pause', '', m === 'paused' ? ICON_PLAY : ICON_PAUSE],
      ['Terminer', 'stop', 'primary', ICON_STOP]]);
  } else if (m === 'busy') {
    // « Nouveau » dès maintenant : deux réunions s'enchaînent sans attendre la fin de la transcription.
    buttons([['Supprimer', 'ask-delete'], ['Nouvel enregistrement', 'new', 'primary']]);
    $('hint').textContent = 'Transcription complète en cours…';
  }
  else if (m === 'done') {
    buttons([['Copier', 'copy'], ['Ouvrir', 'open'], ['Dossier', 'folder'], ['Nouveau', 'new', 'primary']]);
    const d = document.createElement('button'); d.className = 'b icon'; d.title = 'Supprimer cet enregistrement (essai)';
    d.innerHTML = ICON_TRASH; d.onclick = () => action('ask-delete'); bar.insertBefore(d, bar.children[1]);
  } else if (m === 'deleted') { buttons([]); $('hint').textContent = 'Audio, transcription et fichier du dépôt supprimés.'; }
  else if (m === 'error') { buttons([['Dossier', 'folder'], ['Fermer', 'close', 'primary']]); }
  if (pillWasAsking) pillAsk(true);
  if (cardWasAsking) card.classList.add('asking');
  recHint();
}
function showTab(t) {
  tab = t; $('t-sum').classList.toggle('on', t === 'sum'); $('t-txt').classList.toggle('on', t === 'txt');
  if (!result) return;
  if (t === 'sum') body.innerHTML = result.summary ? md(result.summary) : '<p>' + esc(result.note || 'Aucun compte rendu.') + '</p>';
  else body.innerHTML = result.text ? result.text.split('\n').map((l) => '<p>' + esc(l) + '</p>').join('') : '<p>Rien n\'a été entendu.</p>';
  body.scrollTop = 0;
}
function action(cmd) {
  if (cmd === 'ask-delete') ask('Supprimer audio, texte et dépôt ?', 'Garder', 'delete');
  else if (cmd === 'copy') send('copy', { text: tab === 'sum' && result && result.summary ? result.summary : (result ? result.text : '') });
  else send(cmd);
}
window.vs = {
  layout(l) {
    layout = l; document.body.className = 'l-' + l;
    if (l === 'full') stopAutohide(); else if (mode === 'done') armAutohide();
    requestAnimationFrame(() => requestAnimationFrame(() => send('shadow')));
  },
  start(t, sys) {
    trig = t || trig; acc = 0; since = Date.now(); result = null; body.innerHTML = '';
    body.dataset.empty = 'La transcription apparaît ici pendant que vous parlez…' + (sys ? ' (micro + ' + sys + ')' : '');
    hist.fill(0); bars.forEach((e) => e.style.height = '2px'); pbars.forEach((e) => e.style.height = '2px');
    card.classList.remove('asking');
    micMsg = ''; // nouvel enregistrement : l'alerte micro du précédent ne le concerne pas
    clearInterval(tick); tick = setInterval(() => showTime(elapsed()), 250); showTime(0);
    setMode('rec', 'Enregistrement');
  },
  // Nombre d'enregistrements précédents encore en cours de traitement.
  pending(n) { pend = n || 0; recHint(); },
  // Le micro ne livre rien (motif) ou livre de nouveau du son (chaîne vide).
  mic(msg) { micMsg = msg || ''; recHint(); },
  level(v) {
    if (mode !== 'rec') return;
    const a = Math.min(1, Math.sqrt(v * 9));
    if (layout === 'pill') {
      psmooth = Math.max(a, psmooth * 0.7); pt += 1;
      pbars.forEach((e, i) => e.style.height = (2 + 14 * psmooth * pshape[i] * (0.75 + 0.25 * Math.sin(pt * 0.9 + i * 1.7))).toFixed(1) + 'px');
      return;
    }
    hist.shift(); hist.push(a);
    bars.forEach((e, i) => e.style.height = (2 + 26 * hist[i]).toFixed(1) + 'px');
  },
  live(items) {
    if (mode === 'deleted') return;
    const atEnd = body.scrollHeight - body.scrollTop - body.clientHeight < 30;
    for (const [t, txt] of items) { const p = document.createElement('p'); p.className = 'line';
      p.innerHTML = '<b>' + fmt(t) + '</b>' + esc(txt); body.appendChild(p); }
    if (atEnd) body.scrollTop = body.scrollHeight;
  },
  paused(p) {
    if (p) { acc = elapsed(); since = 0; setMode('paused', 'En pause', 'en pause'); }
    else { since = Date.now(); setMode('rec', 'Enregistrement'); }
  },
  busy(pct) {
    // Supprimé : une progression en retard ne doit pas faire revenir la pastille et sa poubelle.
    if (mode === 'deleted') return;
    if (mode !== 'busy') { acc = elapsed(); since = 0; clearInterval(tick); setMode('busy', 'Transcription…', 'Transcription…'); }
    if (pct >= 0) {
      $('title').textContent = 'Transcription… ' + pct + ' %'; $('prog').style.width = pct + '%';
      setPillLabel(pct > 100 ? 'Compte rendu (LLM)…' : pct == 100 ? 'Finalisation…' : 'Transcription ' + pct + ' %');
      if (pct > 100) { $('title').textContent = 'Compte rendu et sujet (LLM)…'; $('prog').style.width = '100%'; }
    }
  },
  done(r) {
    if (mode === 'deleted') return;
    result = r; clearInterval(tick); showTime(r.duration || acc);
    setMode('done', r.title || 'Terminé', r.title || 'Terminé');
    plabel.title = r.file || '';
    const name = r.file ? r.file.split('/').pop() : '';
    $('hint').textContent = name ? '→ ' + name : (r.note || '');
    $('hint').title = [r.file, r.note].filter(Boolean).join('\n');
    showTab(r.summary ? 'sum' : 'txt');
    $('t-sum').style.display = r.summary ? '' : 'none';
    if (layout === 'pill') armAutohide();
  },
  error(msg) { if (mode === 'deleted') return; clearInterval(tick); setMode('error', 'Erreur', 'Erreur'); body.innerHTML = '<p>' + esc(msg) + '</p>'; },
  deleted() {
    result = null; clearInterval(tick); setMode('deleted', 'Supprimé', 'Supprimé');
    body.innerHTML = ''; body.dataset.empty = '';
    setTimeout(() => { if (mode === 'deleted') send('close'); }, 1300);
  },
};
setMode('rec', 'Enregistrement');
$('t-sum').onclick = () => showTab('sum');
$('t-txt').onclick = () => showTab('txt');
$('min').onclick = () => send('compact');
$('x').onclick = () => { if (mode === 'rec' || mode === 'paused') ask('Supprimer cet enregistrement ?', 'Continuer', 'cancel'); else send('close'); };
$('keep').onclick = () => card.classList.remove('asking');
$('del').onclick = () => { card.classList.remove('asking'); send(askCmd); };
$('hide').onclick = () => send('hide');
$('phide').onclick = () => send('hide');
$('pdel').onclick = () => { if (pill.classList.contains('asking')) { pillAsk(false); send('delete'); } else pillAsk(true); };
$('pnodel').onclick = () => pillAsk(false);
$('ppause').onclick = () => send(mode === 'paused' ? 'resume' : 'pause');
$('pstop').onclick = () => send('stop');
$('pnew').onclick = () => send('new');
$('pexp').onclick = () => send('expand');
$('pclose').onclick = () => send('close');
$('drag').addEventListener('mousedown', (e) => { if (!e.target.closest('button') && e.button === 0) send('drag'); });
pill.addEventListener('mousedown', (e) => {
  if (e.button !== 0 || e.target.closest('button')) return;
  if (mode === 'done' && e.target.closest('#plabel') && !pill.classList.contains('asking')) { send('expand'); return; }
  send('drag');
});
pill.addEventListener('mouseenter', stopAutohide);
pill.addEventListener('mouseleave', () => { if (layout === 'pill' && mode === 'done') armAutohide(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && mode !== 'rec' && mode !== 'paused') send('close'); });
</script></body></html>"#;
