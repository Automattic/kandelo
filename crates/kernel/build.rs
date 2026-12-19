// WHY a build script:
// - the in-thread kernel experiment (`direct-entry`) needs the linker to
//   export the shadow-stack pointer and the TLS initializer so a host can give
//   each kernel instance its own stack and TLS block in the shared kernel
//   memory. Link arguments in .cargo/config.toml cannot depend on a crate
//   feature.
// - a Wasm kernel embeds the syscall submit modules and the fork resume
//   generator, each built with its own link flags (build/syscall_submit.rs,
//   build/fork_resume.rs).
#[path = "build/fork_resume.rs"]
mod fork_resume;
#[path = "build/syscall_submit.rs"]
mod syscall_submit;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/syscall_submit.rs");
    println!("cargo:rerun-if-changed=build/fork_resume.rs");
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "wasm32" || a == "wasm64");
    if wasm && std::env::var_os("CARGO_FEATURE_DIRECT_ENTRY").is_some() {
        for sym in ["__stack_pointer", "__wasm_init_tls", "__tls_size", "__tls_align", "__tls_base", "KANDELO_DIRECT_BOOT"] {
            println!("cargo:rustc-cdylib-link-arg=--export={sym}");
        }
    }
    if wasm {
        let manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let workspace = manifest.join("../..");
        let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        for (width, variable) in [
            (syscall_submit::Width::Memory32, "KANDELO_SYSCALL_SUBMIT32_WASM"),
            (syscall_submit::Width::Memory64, "KANDELO_SYSCALL_SUBMIT64_WASM"),
        ] {
            let module = syscall_submit::build(&workspace, &out_dir, width);
            println!("cargo:rustc-env={variable}={}", module.display());
        }
        let generator = fork_resume::build(&workspace, &out_dir);
        println!("cargo:rustc-env=KANDELO_FORK_RESUME32_WASM={}", generator.display());
    }
}
