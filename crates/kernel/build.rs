// WHY a build script: the in-thread kernel experiment (`direct-entry`) needs
// the linker to export the shadow-stack pointer and the TLS initializer so a
// host can give each kernel instance its own stack and TLS block in the
// shared kernel memory. Link arguments in .cargo/config.toml cannot depend on
// a crate feature.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "wasm32" || a == "wasm64");
    if wasm && std::env::var_os("CARGO_FEATURE_DIRECT_ENTRY").is_some() {
        for sym in ["__stack_pointer", "__wasm_init_tls", "__tls_size", "__tls_align", "__tls_base", "KANDELO_DIRECT_BOOT"] {
            println!("cargo:rustc-cdylib-link-arg=--export={sym}");
        }
    }
}
