//! Lie la bibliothèque d'exécution de clang (`libclang_rt.osx.a`).
//!
//! whisper.cpp (Metal) teste la version de macOS à l'exécution (`@available`), ce qui appelle
//! `__isPlatformVersionAtLeast` quand le SDK est plus récent que la version minimale visée
//! (macOS 14). rustc lie sans les bibliothèques par défaut de clang : sans cette ligne,
//! l'édition des liens échoue avec un SDK récent (Xcode 16 et suivants).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let Ok(out) = std::process::Command::new("xcrun").args(["clang", "-print-resource-dir"]).output() else {
        return;
    };
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let lib = std::path::Path::new(&dir).join("lib/darwin/libclang_rt.osx.a");
    if lib.exists() {
        println!("cargo:rustc-link-arg={}", lib.display());
    } else {
        println!("cargo:warning=libclang_rt.osx.a introuvable ({}) : l'édition des liens peut échouer", lib.display());
    }
}
