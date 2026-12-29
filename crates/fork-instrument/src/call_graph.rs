//! Original function identities used by analysis reports and loader discovery.

pub(crate) fn is_dynamic_linker_function_import(module: &str, name: &str) -> bool {
    wasm_posix_program_abi::program_extensions::is_process_loader_import(module, name)
}

/// A classification of a discovered function for JSON output.
#[derive(Debug)]
pub struct FuncEntry {
    pub name: String,
    pub is_import: bool,
}
