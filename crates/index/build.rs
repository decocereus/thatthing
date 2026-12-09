//! Compiles the tiny Objective-C bridge to Apple's on-device `NLContextualEmbedding` on macOS.

fn main() {
    println!("cargo:rerun-if-changed=native/apple_embed.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("native/apple_embed.m")
        .flag("-fobjc-arc")
        .flag("-fobjc-arc-exceptions")
        .warnings(true)
        .compile("engram_apple_embed");
    println!("cargo:rustc-link-lib=framework=NaturalLanguage");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
