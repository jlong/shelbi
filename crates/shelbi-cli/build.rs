//! Give the `shelbi` binary's main thread the 8 MiB stack it has on Linux and
//! macOS. Windows reserves only 1 MiB for it, which a debug build overflows
//! before `main` gets past argument parsing (clap's derive over the whole
//! command tree builds large frames).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os == "windows" {
        if env == "msvc" {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
}
