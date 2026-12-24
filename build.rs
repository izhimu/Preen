fn main() {
    println!("cargo:rerun-if-changed=packaging/windows/preen.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=PREEN_RELEASE_BUILD");

    // Match the 8 MiB main-thread stack Linux/macOS give by default; debug clap
    // command construction overflows the Windows 1 MiB default.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => println!("cargo:rustc-link-arg=/STACK:8388608"),
            Ok("gnu") => println!("cargo:rustc-link-arg=-Wl,--stack,8388608"),
            _ => {}
        }
    }

    #[cfg(windows)]
    if std::env::var_os("CARGO_FEATURE_GUI").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        embed_resource::compile("packaging/windows/preen.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed Windows application icon resource");
    }
}
