//! Embeds assets/dragon.ico as the Windows executable icon. Never fails the
//! build: a missing icon or resource compiler only prints a warning.

fn main() {
    println!("cargo:rerun-if-changed=assets/dragon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_icon();
}

#[cfg(windows)]
fn embed_icon() {
    let icon = std::path::Path::new("assets/dragon.ico");
    if !icon.exists() {
        println!("cargo:warning=assets/dragon.ico missing, exe icon not embedded");
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/dragon.ico");
    if let Err(err) = res.compile() {
        println!("cargo:warning=could not embed exe icon: {err}");
    }
}

#[cfg(not(windows))]
fn embed_icon() {}
