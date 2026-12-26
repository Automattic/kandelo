//! What a program needs of the process it runs in.
//!
//! This is read once for every launch, so it is one walk that never looks at
//! more function headers than it has to.

use alloc::vec::Vec;

use wasmparser::{ExternalKind, Parser, Payload, TypeRef};

use crate::facts::{MarkerAnswer, const_expr_address, is_wasm_module, read_marker_body};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchFacts {
    pub pointer_width: u8,
    /// The size of the memory it imports, in pages. 0 when it imports none: a
    /// WASI program brings its own.
    pub minimum_pages: u64,
    pub maximum_pages: Option<u64>,
    /// The first address its linker left free.
    pub heap_base: Option<u64>,
    /// How many threads it says it may have (`__wasm_posix_thread_slots`).
    pub thread_slots: Option<i32>,
    /// The size and alignment of a thread's TLS block.
    pub tls: Option<(u64, u64)>,
}

/// Read what `bytes` needs, or `None` when they are not a module.
pub fn read_launch_facts(bytes: &[u8]) -> Option<LaunchFacts> {
    if !is_wasm_module(bytes) {
        return None;
    }
    let (mut memory, mut own_memory) = (None, None);
    let (mut imported_globals, mut imported_functions) = (0u32, 0u32);
    let mut globals: Vec<Option<u64>> = Vec::new();
    let (mut heap_base, mut tls_size, mut tls_align, mut slots) = (None, None, None, None);
    let mut bodies = 0u32;
    let mut thread_slots = None;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.ok()? {
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    match import.ok()?.ty {
                        TypeRef::Memory(ty) if memory.is_none() => memory = Some(ty),
                        TypeRef::Global(_) => imported_globals += 1,
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => imported_functions += 1,
                        _ => {}
                    }
                }
            }
            Payload::MemorySection(reader) => {
                own_memory = reader.into_iter().next().transpose().ok()?;
            }
            Payload::GlobalSection(reader) => {
                for global in reader {
                    globals.push(const_expr_address(&global.ok()?));
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.ok()?;
                    match (export.kind, export.name) {
                        (ExternalKind::Global, "__heap_base") => heap_base = Some(export.index),
                        (ExternalKind::Global, "__tls_size") => tls_size = Some(export.index),
                        (ExternalKind::Global, "__tls_align") => tls_align = Some(export.index),
                        (ExternalKind::Func, name)
                            if name == wasm_posix_program_abi::abi::THREAD_SLOT_DECL_EXPORT =>
                        {
                            slots = Some(export.index);
                        }
                        _ => {}
                    }
                }
                if slots.is_none() {
                    break;
                }
            }
            Payload::CodeSectionEntry(body) => {
                if slots == imported_functions.checked_add(bodies) {
                    thread_slots = match read_marker_body(&body) {
                        Some(MarkerAnswer::Constant(count)) => Some(count),
                        // The instrumenter wrapped it; follow the call.
                        Some(MarkerAnswer::Call(_)) => crate::read_thread_slot_declaration(bytes),
                        None => None,
                    };
                    break;
                }
                bodies += 1;
            }
            _ => {}
        }
    }
    let value = |index: Option<u32>| {
        let index = index?.checked_sub(imported_globals)? as usize;
        globals.get(index).copied().flatten()
    };
    Some(LaunchFacts {
        pointer_width: if memory.or(own_memory).is_some_and(|ty| ty.memory64) { 8 } else { 4 },
        minimum_pages: memory.map_or(0, |ty| ty.initial),
        maximum_pages: memory.and_then(|ty| ty.maximum),
        heap_base: value(heap_base),
        thread_slots,
        tls: value(tls_size).zip(value(tls_align)),
    })
}
