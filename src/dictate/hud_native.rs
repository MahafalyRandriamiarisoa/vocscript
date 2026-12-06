//! Bulle d'état native (AppKit), sans WebKit.
//!
//! La première bulle était une page web : WebKit ne dessine une page que s'il croit sa fenêtre
//! visible, et il se trompait deux fois (après une veille le 17/11, et sur l'espace d'une app en
//! plein écran le 03/12) : la fenêtre s'affichait mais restait vide, donc invisible. Ici tout est
//! dessiné par AppKit (boîtes arrondies et texte), dans un panneau flottant non activant qui
//! passe au-dessus des apps en plein écran et laisse passer les clics.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBox, NSBoxType, NSColor, NSFont, NSFontWeightMedium, NSLineBreakMode, NSPanel, NSTextField,
    NSTitlePosition, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::time::Instant;

pub const W: f64 = 460.0;
pub const H: f64 = 52.0;
const PILL_H: f64 = 36.0;
const BARS: usize = 11;
const BAR_W: f64 = 3.0;
const BAR_GAP: f64 = 3.0;
const BARS_MAX_H: f64 = 22.0;

/// Ce qu'affiche la bulle pour un mode : couleur du point, barres visibles, texte en couleur
/// pleine, point qui pulse.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Look {
    pub dot: (f64, f64, f64),
    pub bars: bool,
    pub strong_text: bool,
    pub pulse: bool,
    pub wave: bool,
}

pub(crate) fn look(mode: &str, dark: bool) -> Look {
    let muted = if dark { (0.957, 0.957, 0.961) } else { (0.094, 0.094, 0.106) };
    let l = |dot, bars, strong_text, pulse, wave| Look { dot, bars, strong_text, pulse, wave };
    match mode {
        "busy" => l((1.0, 0.839, 0.039), true, false, false, true),
        "command" => l((0.392, 0.824, 1.0), true, false, true, false),
        "ok" => l((0.188, 0.820, 0.345), false, false, false, false),
        "warn" => l((1.0, 0.624, 0.039), false, true, false, false),
        "hint" => l(muted, false, false, false, false),
        // "hold", "free" : prise en cours
        _ => l((1.0, 0.271, 0.227), true, false, true, false),
    }
}

/// Hauteur de la barre `i` pour un niveau lissé `smooth` (0..1) à l'image `t` (même forme que
/// l'ancienne bulle : plus haute au centre, légère ondulation).
pub(crate) fn bar_height(i: usize, smooth: f32, t: u32) -> f64 {
    let half = (BARS - 1) as f32 / 2.0;
    let d = (i as f32 - half).abs() / half;
    let shape = 1.0 - 0.6 * d * d;
    let a = (smooth * 9.0).sqrt().min(1.0);
    let j = 0.75 + 0.25 * (t as f32 * 0.9 + i as f32 * 1.7).sin();
    (3.0 + 19.0 * a * shape * j) as f64
}

pub struct NativeHud {
    panel: Retained<NSPanel>,
    mtm: MainThreadMarker,
    pill: Retained<NSBox>,
    dot: Retained<NSBox>,
    bars: Vec<Retained<NSBox>>,
    label: Retained<NSTextField>,
    look: Look,
    dark: bool,
    smooth: f32,
    frame: u32,
    since: Instant,
    /// Dernières hauteurs des barres (pour les recentrer sans les recalculer).
    heights: [f64; BARS],
    bars_x: f64,
}

fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)
}

fn custom_box(mtm: MainThreadMarker, radius: f64) -> Retained<NSBox> {
    let b = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)));
    b.setBoxType(NSBoxType::Custom);
    b.setTitlePosition(NSTitlePosition::NoTitle);
    b.setContentViewMargins(NSSize::new(0.0, 0.0));
    b.setBorderWidth(0.0);
    b.setCornerRadius(radius);
    b
}

impl NativeHud {
    pub fn new(panel: Retained<NSPanel>, mtm: MainThreadMarker) -> Option<Self> {
        let content = panel.contentView()?;
        let pill = custom_box(mtm, PILL_H / 2.0);
        pill.setBorderWidth(1.0);
        pill.setBorderColor(&rgba(0.5, 0.5, 0.5, 0.22));
        let dot = custom_box(mtm, 4.0);
        let bars: Vec<_> = (0..BARS).map(|_| custom_box(mtm, BAR_W / 2.0)).collect();
        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium })));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        label.setMaximumNumberOfLines(1);
        content.addSubview(&pill);
        for v in std::iter::once(&*dot as &NSView).chain(bars.iter().map(|b| &**b as &NSView)) {
            pill.addSubview(v);
        }
        pill.addSubview(&label);
        // L'ombre de la fenêtre suit la forme dessinée (pastille arrondie), pas le rectangle.
        panel.setHasShadow(true);
        Some(Self {
            panel,
            mtm,
            pill,
            dot,
            bars,
            label,
            look: look("hint", true),
            dark: true,
            smooth: 0.0,
            frame: 0,
            since: Instant::now(),
            heights: [3.0; BARS],
            bars_x: 0.0,
        })
    }

    fn is_dark(&self) -> bool {
        NSApplication::sharedApplication(self.mtm).effectiveAppearance().name().to_string().contains("Dark")
    }

    /// Applique un mode et un texte : couleurs, barres, largeur de la pastille.
    pub fn state(&mut self, mode: &str, label: &str) {
        self.dark = self.is_dark();
        self.look = look(mode, self.dark);
        self.since = Instant::now();
        let (bg, fg, muted) = if self.dark {
            (rgba(0.094, 0.094, 0.106, 0.92), rgba(0.957, 0.957, 0.961, 1.0), rgba(0.957, 0.957, 0.961, 0.72))
        } else {
            (rgba(0.98, 0.98, 0.98, 0.95), rgba(0.094, 0.094, 0.106, 1.0), rgba(0.094, 0.094, 0.106, 0.62))
        };
        self.pill.setFillColor(&bg);
        let (r, g, b) = self.look.dot;
        self.dot.setFillColor(&rgba(r, g, b, 1.0));
        self.dot.setAlphaValue(1.0);
        for bar in &self.bars {
            bar.setFillColor(&fg);
            bar.setHidden(!self.look.bars);
        }
        self.label.setStringValue(&NSString::from_str(label));
        self.label.setTextColor(Some(if self.look.strong_text { &fg } else { &muted }));
        if mode == "busy" || !self.look.bars {
            self.smooth = 0.0;
            self.heights = [3.0; BARS];
        }
        self.layout();
    }

    fn layout(&mut self) {
        let text = self.label.fittingSize();
        let bars_w = if self.look.bars { BARS as f64 * BAR_W + (BARS - 1) as f64 * BAR_GAP + 10.0 } else { 0.0 };
        let fixed = 12.0 + 8.0 + 10.0 + bars_w + 14.0;
        let label_w = text.width.ceil().min(W - 10.0 - fixed).max(0.0);
        let pill_w = fixed + label_w;
        self.pill.setFrame(NSRect::new(
            NSPoint::new(((W - pill_w) / 2.0).round(), (H - PILL_H) / 2.0),
            NSSize::new(pill_w, PILL_H),
        ));
        let mid = PILL_H / 2.0;
        self.dot.setFrame(NSRect::new(NSPoint::new(12.0, mid - 4.0), NSSize::new(8.0, 8.0)));
        self.bars_x = 12.0 + 8.0 + 10.0;
        self.place_bars();
        let x = 12.0 + 8.0 + 10.0 + bars_w;
        let th = text.height.ceil();
        self.label.setFrame(NSRect::new(NSPoint::new(x, (mid - th / 2.0).round()), NSSize::new(label_w, th)));
        self.panel.invalidateShadow();
    }

    fn place_bars(&self) {
        let mid = PILL_H / 2.0;
        for (i, bar) in self.bars.iter().enumerate() {
            let h = self.heights[i].clamp(3.0, BARS_MAX_H);
            let x = self.bars_x + i as f64 * (BAR_W + BAR_GAP);
            bar.setFrame(NSRect::new(NSPoint::new(x, mid - h / 2.0), NSSize::new(BAR_W, h)));
        }
    }

    /// Vu-mètre (niveau RMS du micro).
    pub fn level(&mut self, v: f32) {
        if !self.look.bars || self.look.wave {
            return;
        }
        self.smooth = v.max(self.smooth * 0.7);
        self.frame = self.frame.wrapping_add(1);
        for i in 0..BARS {
            self.heights[i] = bar_height(i, self.smooth, self.frame);
        }
        self.place_bars();
    }

    /// Animation : point qui pulse pendant une prise, vague pendant une transcription.
    pub fn tick(&mut self) {
        let t = self.since.elapsed().as_secs_f64();
        if self.look.pulse {
            let a = 0.675 + 0.325 * (t * std::f64::consts::TAU / 1.3).cos();
            self.dot.setAlphaValue(a);
        }
        if self.look.wave {
            for (i, h) in self.heights.iter_mut().enumerate() {
                let phase = (t - i as f64 * 0.07) * std::f64::consts::TAU;
                *h = 3.0 + 9.0 * (0.5 - 0.5 * phase.cos());
            }
            self.place_bars();
        }
    }

    pub fn animating(&self) -> bool {
        self.look.pulse || self.look.wave
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_have_distinct_looks() {
        assert!(look("hold", true).bars && look("hold", true).pulse);
        assert!(look("busy", true).wave && !look("busy", true).pulse);
        assert!(!look("warn", false).bars && look("warn", false).strong_text);
        assert!(!look("ok", true).bars && !look("hint", true).bars);
        assert_ne!(look("command", true).dot, look("hold", true).dot);
    }

    #[test]
    fn bars_are_tallest_in_the_middle_and_stay_in_bounds() {
        for t in 0..50 {
            for i in 0..BARS {
                let h = bar_height(i, 1.0, t);
                assert!((3.0..=BARS_MAX_H + 0.01).contains(&h), "{h}");
            }
        }
        assert!(bar_height(BARS / 2, 1.0, 0) > bar_height(0, 1.0, 0));
        assert!((bar_height(3, 0.0, 7) - 3.0).abs() < 1e-6, "silence : barres au minimum");
    }
}
