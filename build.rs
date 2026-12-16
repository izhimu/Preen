fn main() {
    println!("cargo:rerun-if-changed=packaging/windows/preen.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=PREEN_RELEASE_BUILD");

    #[cfg(windows)]
    if std::env::var_os("CARGO_FEATURE_GUI").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        embed_resource::compile("packaging/windows/preen.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed Windows application icon resource");
    }
}
