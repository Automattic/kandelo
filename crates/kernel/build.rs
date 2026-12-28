// WHY a build script:
// - the in-thread kernel experiment (`direct-entry`) needs the linker to
//   export the shadow-stack pointer and the TLS initializer so a host can give
//   each kernel instance its own stack and TLS block in the shared kernel
//   memory. Link arguments in .cargo/config.toml cannot depend on a crate
//   feature.
// - a Wasm kernel embeds the syscall submit modules, the functions of WASI,
//   the fork resume generator, the retirement checks rewriter, the network
//   gateway and the reader of Wasm files, each built with its own link flags
//   (build/program_module.rs, build/private_module.rs).
#[path = "build/private_module.rs"]
mod private_module;
#[path = "build/program_module.rs"]
mod program_module;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/program_module.rs");
    println!("cargo:rerun-if-changed=build/private_module.rs");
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
        use program_module::{SYSCALL_SUBMIT, WASI, Width};
        for (module, width, variable) in [
            (SYSCALL_SUBMIT, Width::Memory32, "KANDELO_SYSCALL_SUBMIT32_WASM"),
            (SYSCALL_SUBMIT, Width::Memory64, "KANDELO_SYSCALL_SUBMIT64_WASM"),
            (WASI, Width::Memory32, "KANDELO_WASI32_WASM"),
        ] {
            let module = program_module::build(&workspace, &out_dir, &module, width);
            println!("cargo:rustc-env={variable}={}", module.display());
        }
        for (module, variable) in [
            (private_module::FORK_RESUME, "KANDELO_FORK_RESUME32_WASM"),
            (private_module::RETIREMENT_CHECKS, "KANDELO_RETIREMENT_CHECKS32_WASM"),
            (private_module::NET_GATEWAY, "KANDELO_NET_GATEWAY32_WASM"),
            (private_module::WASM_READER, "KANDELO_WASM_READER32_WASM"),
        ] {
            let module = private_module::build(&workspace, &out_dir, &module);
            println!("cargo:rustc-env={variable}={}", module.display());
        }
    }
}
