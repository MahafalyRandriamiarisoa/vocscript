//! Lecture du champ de saisie de l'application active via l'API Accessibilité de macOS, pour
//! apprendre des corrections que l'utilisateur fait après une dictée (voir `learn`).
//! Lecture seule, en mémoire : rien de ce qui est lu n'est écrit ni journalisé.

/// Champ qui a le focus dans une application.
#[derive(Debug, Default)]
pub struct Focus {
    /// Rôle Accessibilité (« AXTextArea », « AXTextField », « AXWebArea »…).
    pub role: String,
    /// Texte du champ, s'il en expose un.
    pub value: Option<String>,
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Focus;
    use std::ffi::{c_char, c_void};

    type CFTypeRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateSystemWide() -> CFTypeRef;
        fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        fn AXUIElementCopyAttributeValue(el: CFTypeRef, attr: CFTypeRef, value: *mut CFTypeRef) -> i32;
        fn AXUIElementSetAttributeValue(el: CFTypeRef, attr: CFTypeRef, value: CFTypeRef) -> i32;
        fn AXUIElementGetPid(el: CFTypeRef, pid: *mut i32) -> i32;
        fn AXUIElementSetMessagingTimeout(el: CFTypeRef, seconds: f32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: isize, enc: u32, ext: u8) -> CFTypeRef;
        fn CFStringGetLength(s: CFTypeRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
        fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, size: isize, enc: u32) -> u8;
        static kCFBooleanTrue: CFTypeRef;
    }

    /// Référence Core Foundation possédée : libérée à la sortie de portée.
    struct Owned(CFTypeRef);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) }
            }
        }
    }

    fn cfstr(s: &str) -> Owned {
        Owned(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    fn string_of(cf: &Owned) -> Option<String> {
        unsafe {
            if cf.0.is_null() || CFGetTypeID(cf.0) != CFStringGetTypeID() {
                return None;
            }
            let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(cf.0), UTF8) + 1;
            let mut buf = vec![0u8; size as usize];
            if CFStringGetCString(cf.0, buf.as_mut_ptr() as *mut c_char, size, UTF8) == 0 {
                return None;
            }
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            buf.truncate(end);
            String::from_utf8(buf).ok()
        }
    }

    fn attr(el: &Owned, name: &str) -> Option<Owned> {
        let mut out: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(el.0, cfstr(name).0, &mut out) };
        (err == 0 && !out.is_null()).then_some(Owned(out))
    }

    /// Application qui a le focus clavier.
    pub fn focused_app_pid() -> Option<i32> {
        let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
        unsafe { AXUIElementSetMessagingTimeout(sys.0, 1.0) };
        let app = attr(&sys, "AXFocusedApplication")?;
        let mut pid = 0;
        (unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0).then_some(pid)
    }

    fn app(pid: i32) -> Owned {
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        // une application figée ne doit pas bloquer la surveillance
        unsafe { AXUIElementSetMessagingTimeout(app.0, 1.0) };
        app
    }

    pub fn focused(pid: i32) -> Option<Focus> {
        let el = attr(&app(pid), "AXFocusedUIElement")?;
        Some(Focus {
            role: attr(&el, "AXRole").and_then(|r| string_of(&r)).unwrap_or_default(),
            value: attr(&el, "AXValue").and_then(|v| string_of(&v)),
        })
    }

    /// Les applications Electron (Claude, Slack, VS Code…) ne publient leur contenu qu'à la
    /// demande : cet attribut le leur demande, sans les effets de bord de « AXEnhancedUserInterface ».
    pub fn request_web_content(pid: i32) -> bool {
        unsafe { AXUIElementSetAttributeValue(app(pid).0, cfstr("AXManualAccessibility").0, kCFBooleanTrue) == 0 }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Focus;
    pub fn focused_app_pid() -> Option<i32> {
        None
    }
    pub fn focused(_pid: i32) -> Option<Focus> {
        None
    }
    pub fn request_web_content(_pid: i32) -> bool {
        false
    }
}

pub use imp::{focused, focused_app_pid, request_web_content};
