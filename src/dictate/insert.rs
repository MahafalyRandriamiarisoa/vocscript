//! Insertion du texte dans l'application active et lecture de la sélection.

use anyhow::{Context, Result, anyhow};
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use std::time::Duration;

fn enigo() -> Result<Enigo> {
    Enigo::new(&Settings::default()).map_err(|e| anyhow!("simulation clavier indisponible : {e:?}"))
}

/// Touche d'une lettre pour un raccourci ⌘/Ctrl.
///
/// macOS : code de touche physique (kVK_ANSI_*), surtout pas `Key::Unicode` : enigo y cherche
/// la touche dans la disposition clavier (TISGetInputSourceProperty), ce que macOS 14 n'autorise
/// que sur le fil principal ; appelé depuis le fil de reconnaissance, le démon était tué
/// (EXC_BREAKPOINT dans dispatch_assert_queue). C et V sont au même endroit en QWERTY et AZERTY.
fn letter_key(c: char) -> Key {
    #[cfg(target_os = "macos")]
    {
        match c {
            'v' => return Key::Other(9),
            'c' => return Key::Other(8),
            _ => {}
        }
    }
    Key::Unicode(c)
}

fn shortcut_cmd(c: char) -> Result<()> {
    let mut e = enigo()?;
    #[cfg(target_os = "macos")]
    let modifier = Key::Meta;
    #[cfg(not(target_os = "macos"))]
    let modifier = Key::Control;
    e.key(modifier, Direction::Press).map_err(|e| anyhow!("{e:?}"))?;
    let r = e.key(letter_key(c), Direction::Click).map_err(|e| anyhow!("{e:?}"));
    e.key(modifier, Direction::Release).map_err(|e| anyhow!("{e:?}"))?;
    r
}

/// Insère `text` selon le mode : "paste" (presse-papiers + Cmd+V), "type" (frappe), "clipboard".
pub fn insert(text: &str, mode: &str, restore_clipboard: bool) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    match mode {
        "type" => {
            let mut e = enigo()?;
            e.text(text).map_err(|e| anyhow!("frappe simulée : {e:?}"))?;
            Ok(())
        }
        "clipboard" => {
            arboard::Clipboard::new()?.set_text(text.to_string())?;
            Ok(())
        }
        _ => {
            let mut cb = arboard::Clipboard::new().context("presse-papiers")?;
            let previous = if restore_clipboard { cb.get_text().ok() } else { None };
            cb.set_text(text.to_string())?;
            std::thread::sleep(Duration::from_millis(40));
            shortcut_cmd('v')?;
            if let Some(prev) = previous {
                // laisse à l'application le temps de lire le presse-papiers avant restauration
                std::thread::sleep(Duration::from_millis(300));
                if cb.get_text().ok().as_deref() == Some(text) {
                    let _ = cb.set_text(prev);
                }
            }
            Ok(())
        }
    }
}

/// Copie la sélection courante (Cmd+C) et restaure le presse-papiers.
pub fn copy_selection() -> Result<String> {
    let mut cb = arboard::Clipboard::new()?;
    let previous = cb.get_text().ok();
    let sentinel = format!("\u{2063}vocscript-{}", std::process::id());
    cb.set_text(sentinel.clone())?;
    std::thread::sleep(Duration::from_millis(30));
    shortcut_cmd('c')?;
    let mut sel = String::new();
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(25));
        if let Ok(t) = cb.get_text()
            && t != sentinel
        {
            sel = t;
            break;
        }
    }
    match previous {
        Some(p) => {
            let _ = cb.set_text(p);
        }
        None => {
            let _ = cb.clear();
        }
    }
    Ok(sel)
}
