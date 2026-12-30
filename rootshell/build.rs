fn main() {
    // Swipterm shares the iSH socket backend. Only x86 builds can compile
    // the iSH fast paths, which check SSE2 availability again at runtime.
    println!("cargo:rustc-check-cfg=cfg(ish_x86)");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    if cfg!(feature = "ish") && matches!(arch.as_str(), "x86" | "x86_64") {
        println!("cargo:rustc-cfg=ish_x86");
    }
}
