fn main() {
    // Embed an application manifest: per-monitor DPI awareness (so screen
    // coordinates are real pixels) and Common Controls v6 (modern dialogs).
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Snapr.Snapr"))
            .expect("unable to embed manifest file");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
