//! Lecture du drapeau « muet » d'une entrée audio (CoreAudio).
//!
//! Un micro coupé — bouton du casque, visio qui synchronise son état muet avec le casque — ne
//! livre que des zéros, sans aucune erreur : la prise s'ouvre, dure, et ne contient rien. On lit
//! donc le drapeau à l'ouverture pour prévenir tout de suite. Lecture seule : vocscript ne
//! réactive jamais un micro à la place de l'utilisateur (il est peut-être en réunion).

/// Entrée coupée ? `hint` vide : entrée par défaut du système ; sinon le périphérique d'entrée
/// nommé `name`. `None` : périphérique introuvable ou sans réglage « muet ».
#[cfg(target_os = "macos")]
pub fn input_muted(hint: &str, name: &str) -> Option<bool> {
    let id = if hint.trim().is_empty() { imp::default_input()? } else { imp::input_named(name)? };
    imp::muted(id)
}

#[cfg(not(target_os = "macos"))]
pub fn input_muted(_hint: &str, _name: &str) -> Option<bool> {
    None
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectHasProperty(id: u32, addr: *const Address) -> u8;
        fn AudioObjectGetPropertyDataSize(
            id: u32,
            addr: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            id: u32,
            addr: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetCString(s: *const c_void, buf: *mut std::ffi::c_char, size: isize, enc: u32) -> u8;
        fn CFRelease(obj: *const c_void);
    }

    const fn code(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }

    const SYSTEM: u32 = 1; // kAudioObjectSystemObject
    const GLOBAL: u32 = code(b"glob");
    const INPUT: u32 = code(b"inpt");
    const DEVICES: u32 = code(b"dev#");
    const DEFAULT_INPUT: u32 = code(b"dIn ");
    const NAME: u32 = code(b"lnam");
    const STREAMS: u32 = code(b"stm#");
    const MUTE: u32 = code(b"mute");
    const UTF8: u32 = 0x0800_0100;

    fn size_of_property(id: u32, addr: &Address) -> Option<u32> {
        let mut size = 0u32;
        let ok = unsafe { AudioObjectGetPropertyDataSize(id, addr, 0, std::ptr::null(), &mut size) } == 0;
        ok.then_some(size)
    }

    fn read_u32(id: u32, addr: &Address) -> Option<u32> {
        if unsafe { AudioObjectHasProperty(id, addr) } == 0 {
            return None;
        }
        let (mut value, mut size) = (0u32, 4u32);
        let ok = unsafe {
            AudioObjectGetPropertyData(id, addr, 0, std::ptr::null(), &mut size, &mut value as *mut u32 as *mut c_void)
        } == 0;
        (ok && size == 4).then_some(value)
    }

    pub fn default_input() -> Option<u32> {
        read_u32(SYSTEM, &Address { selector: DEFAULT_INPUT, scope: GLOBAL, element: 0 }).filter(|id| *id != 0)
    }

    fn devices() -> Vec<u32> {
        let addr = Address { selector: DEVICES, scope: GLOBAL, element: 0 };
        let Some(bytes) = size_of_property(SYSTEM, &addr) else { return vec![] };
        let mut ids = vec![0u32; bytes as usize / 4];
        let mut size = bytes;
        let ok = unsafe {
            AudioObjectGetPropertyData(SYSTEM, &addr, 0, std::ptr::null(), &mut size, ids.as_mut_ptr() as *mut c_void)
        } == 0;
        if !ok {
            return vec![];
        }
        ids.truncate(size as usize / 4);
        ids
    }

    fn name(id: u32) -> Option<String> {
        let addr = Address { selector: NAME, scope: GLOBAL, element: 0 };
        let mut s: *const c_void = std::ptr::null();
        let mut size = std::mem::size_of::<*const c_void>() as u32;
        let ok = unsafe {
            AudioObjectGetPropertyData(
                id,
                &addr,
                0,
                std::ptr::null(),
                &mut size,
                &mut s as *mut *const c_void as *mut c_void,
            )
        } == 0;
        if !ok || s.is_null() {
            return None;
        }
        let mut buf = [0u8; 512];
        let got =
            unsafe { CFStringGetCString(s, buf.as_mut_ptr() as *mut std::ffi::c_char, buf.len() as isize, UTF8) } != 0;
        unsafe { CFRelease(s) };
        if !got {
            return None;
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }

    fn has_input(id: u32) -> bool {
        size_of_property(id, &Address { selector: STREAMS, scope: INPUT, element: 0 }).is_some_and(|n| n > 0)
    }

    pub fn input_named(wanted: &str) -> Option<u32> {
        devices().into_iter().find(|id| has_input(*id) && name(*id).as_deref() == Some(wanted))
    }

    /// Élément principal d'abord ; sinon les canaux 1 et 2 (coupée si tous ceux qui ont le
    /// réglage le sont).
    pub fn muted(id: u32) -> Option<bool> {
        let at = |element| read_u32(id, &Address { selector: MUTE, scope: INPUT, element });
        if let Some(v) = at(0) {
            return Some(v != 0);
        }
        let channels: Vec<u32> = [1, 2].into_iter().filter_map(at).collect();
        if channels.is_empty() { None } else { Some(channels.iter().all(|v| *v != 0)) }
    }
}
