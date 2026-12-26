//! Prepare private optimizer input without metadata tied to instruction offsets.
use crate::{artifact_io::copy_without_custom, contract_inventory::artifact_identity, native};
use anyhow::{Result, ensure};
use std::io::Write;
use wasmparser::{Parser, Payload};

pub fn prepare(input: &[u8], output: &mut impl Write) -> Result<()> {
    let identity = artifact_identity(input)?;
    ensure!(
        identity.relocatable == 0 && identity.dylink_section_count == 0,
        "pre-optimization requires a main executable"
    );
    ensure!(
        identity.memory_count == 1 && identity.memory64_count == 0,
        "pre-optimization requires a wasm32 executable"
    );
    ensure!(identity.imports_kernel_fork == 1, "pre-optimization requires kernel.kernel_fork");
    // WHY: the placeholders of the SDK's continuation provider only trap until
    // instrumentation gives them their code. wasm-opt inlines and merges them.
    ensure!(
        !links_continuations(input)?,
        "pre-optimization cannot keep the guest-local continuation provider's placeholders; \
         instrument the program as it was linked (`pre = \"none\"`)"
    );
    native::reject_instrumented_input(input)?;
    copy_without_custom(input, output, |name| {
        name == crate::facts::SECTION
            || name == crate::facts::CODE_HASH_SECTION
            || name == crate::debug_info::SECTION
            || name.starts_with(".debug_")
            || name.starts_with(".zdebug_")
    })
}

fn links_continuations(input: &[u8]) -> Result<bool> {
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::ExportSection(exports) = payload? {
            for export in exports {
                if export?.name.starts_with(crate::streaming::combined::PREFIX) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
