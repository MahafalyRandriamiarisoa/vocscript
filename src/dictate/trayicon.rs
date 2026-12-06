//! Icône de la barre des menus : symboles système (SF Symbols) au lieu de texte.
//!
//! L'état de l'application se lit sur l'icône, comme pour une app macOS ordinaire : micro au
//! repos, micro plein rouge pendant une dictée, pastille rouge pendant un enregistrement… Les
//! symboles « modèle » suivent seuls le thème clair ou sombre de la barre ; seuls les états
//! d'enregistrement portent une couleur fixe.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// Modèle en cours de chargement.
    Loading,
    /// Prêt.
    Idle,
    /// Écoute continue active.
    Listening,
    /// Transcription en cours (dictée ou enregistrement).
    Busy,
    /// Dictée en cours.
    Dictating,
    /// Mode commande en cours.
    Command,
    /// Enregistrement (réunion, note vocale) en cours.
    Recording,
    /// Enregistrement en pause.
    Paused,
    /// Modèle indisponible.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tint {
    /// Suit le thème de la barre des menus.
    Template,
    Red,
    Blue,
    Orange,
}

impl Glyph {
    /// Symbole système, description (accessibilité, VoiceOver) et teinte.
    fn spec(self) -> (&'static str, &'static str, Tint) {
        match self {
            Glyph::Loading => ("hourglass", "vocscript : chargement du modèle", Tint::Template),
            Glyph::Idle => ("mic", "vocscript : prêt", Tint::Template),
            Glyph::Listening => ("ear", "vocscript : écoute continue", Tint::Template),
            Glyph::Busy => ("ellipsis", "vocscript : transcription en cours", Tint::Template),
            Glyph::Dictating => ("mic.fill", "vocscript : dictée en cours", Tint::Red),
            Glyph::Command => ("mic.fill", "vocscript : commande en cours", Tint::Blue),
            Glyph::Recording => ("record.circle.fill", "vocscript : enregistrement en cours", Tint::Red),
            Glyph::Paused => ("pause.circle", "vocscript : enregistrement en pause", Tint::Template),
            Glyph::Error => ("exclamationmark.triangle.fill", "vocscript : modèle indisponible", Tint::Orange),
        }
    }
}

/// Affiche `glyph` dans la barre des menus. Faux si le symbole n'a pas pu être posé (l'appelant
/// garde alors un titre en texte).
#[cfg(target_os = "macos")]
pub fn set(tray: &tray_icon::TrayIcon, glyph: Glyph) -> bool {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    let Some(item) = tray.ns_status_item() else { return false };
    let item: &AnyObject = &item;
    let (symbol, description, tint) = glyph.spec();
    let (symbol, description, empty) =
        (NSString::from_str(symbol), NSString::from_str(description), NSString::from_str(""));
    unsafe {
        let button: *mut AnyObject = msg_send![item, button];
        if button.is_null() {
            return false;
        }
        let image: *mut AnyObject =
            msg_send![class!(NSImage), imageWithSystemSymbolName: &*symbol, accessibilityDescription: &*description];
        if image.is_null() {
            return false;
        }
        // 15 pt, graisse normale : le gabarit des icônes système de la barre des menus.
        let mut config: *mut AnyObject =
            msg_send![class!(NSImageSymbolConfiguration), configurationWithPointSize: 15.0f64, weight: 0.0f64];
        let color: *mut AnyObject = match tint {
            Tint::Template => std::ptr::null_mut(),
            Tint::Red => msg_send![class!(NSColor), systemRedColor],
            Tint::Blue => msg_send![class!(NSColor), systemBlueColor],
            Tint::Orange => msg_send![class!(NSColor), systemOrangeColor],
        };
        if !color.is_null() {
            let colors: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: color];
            let palette: *mut AnyObject =
                msg_send![class!(NSImageSymbolConfiguration), configurationWithPaletteColors: colors];
            config = msg_send![config, configurationByApplyingConfiguration: palette];
        }
        let image: *mut AnyObject = msg_send![image, imageWithSymbolConfiguration: config];
        if image.is_null() {
            return false;
        }
        let _: () = msg_send![image, setTemplate: Bool::new(tint == Tint::Template)];
        let _: () = msg_send![button, setImage: image];
        let _: () = msg_send![button, setTitle: &*empty];
    }
    // Le clic est capté par une vue posée sur le bouton (tray-icon), dont la taille n'est
    // recalculée que par ses propres méthodes. L'image change de largeur d'un symbole à l'autre :
    // sans ce recalcul, une partie de l'icône ne répondait plus au clic (« il faut cliquer
    // plusieurs fois »). L'infobulle, qui dit l'état, déclenche ce recalcul.
    let _ = tray.set_tooltip(Some(glyph.spec().1));
    true
}

#[cfg(not(target_os = "macos"))]
pub fn set(_tray: &tray_icon::TrayIcon, _glyph: Glyph) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_capture_states_carry_a_fixed_colour() {
        for g in [Glyph::Loading, Glyph::Idle, Glyph::Listening, Glyph::Busy, Glyph::Paused] {
            assert_eq!(g.spec().2, Tint::Template, "{g:?}");
        }
        assert_eq!(Glyph::Dictating.spec().2, Tint::Red);
        assert_eq!(Glyph::Recording.spec().2, Tint::Red);
        assert_ne!(Glyph::Dictating.spec().0, Glyph::Recording.spec().0, "dictée et enregistrement se distinguent");
    }
}
