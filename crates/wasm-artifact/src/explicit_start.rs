//! The last step of every link: a module without a start section.
//!
//! WHY: an engine runs a start section each time it makes an instance. wasm-ld's
//! fills the memory of a program or library. A thread, a forked child and a
//! `vfork` child get instances too, but their memory is in use, and filling it
//! again would destroy it.

use alloc::vec::Vec;

use wasm_posix_program_abi::abi;
use wasmparser::{ExportSectionReader, ExternalKind, FunctionBody, Operator, Parser, Payload, TypeRef};

use crate::condense::{EXPORT, put_section, put_var_u32};
use crate::facts::FactsError;

/// The module `bytes`, as wasm-ld wrote it, without its start section, or `None`
/// when it has none. What the start did is in up to two exports instead:
/// [`abi::INIT_MEMORY_EXPORT`] and [`abi::INIT_ADDRESSES_EXPORT`].
pub fn with_explicit_start(bytes: &[u8]) -> Result<Option<Vec<u8>>, FactsError> {
    let malformed = |error: wasmparser::BinaryReaderError| FactsError(alloc::format!("malformed module: {error}"));
    let (mut start, mut imported, mut bodies, mut exports) = (None, 0u32, Vec::new(), None);
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(malformed)? {
            Payload::ImportSection(imports) => {
                for import in imports.into_imports() {
                    imported += u32::from(matches!(import.map_err(malformed)?.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)));
                }
            }
            Payload::ExportSection(section) => exports = Some(section),
            Payload::StartSection { func, range } => start = Some((func, range)),
            Payload::CodeSectionStart { .. } if start.is_none() => return Ok(None),
            Payload::CodeSectionEntry(body) => bodies.push(body),
            _ => {}
        }
    }
    let Some((start, start_range)) = start else {
        return Ok(None);
    };
    let body = |function: u32| {
        function.checked_sub(imported).and_then(|index| bodies.get(index as usize))
            .ok_or_else(|| FactsError("the start function is imported".into()))
    };
    // wasm-ld's `__wasm_start` is `call addresses; call memory` when a library
    // needs both. Else the one function that it needs is the start itself.
    let added = match both_calls(body(start)?) {
        Some((addresses, memory)) if only_sets_globals(body(addresses)?) => {
            alloc::vec![(abi::INIT_ADDRESSES_EXPORT, addresses), (abi::INIT_MEMORY_EXPORT, memory)]
        }
        Some(_) => return Err(FactsError("wasm-ld wrote a start function that this SDK does not know".into())),
        None if only_sets_globals(body(start)?) => alloc::vec![(abi::INIT_ADDRESSES_EXPORT, start)],
        None => alloc::vec![(abi::INIT_MEMORY_EXPORT, start)],
    };

    let header = |contents: usize| section_header(bytes, contents);
    let start_at = header(start_range.start)?;
    let (mut count, mut entries, before, after) = match &exports {
        None => (0, Vec::new(), start_at, start_at),
        Some(section) => {
            let range = section.range();
            let first = section.original_position();
            (section.count(), bytes[first..range.end].to_vec(), header(range.start)?, range.end)
        }
    };
    for (name, function) in added {
        if exports.clone().is_some_and(|section| exports_function(section, name)) {
            continue;
        }
        count += 1;
        put_var_u32(name.len() as u32, &mut entries);
        entries.extend_from_slice(name.as_bytes());
        entries.push(0);
        put_var_u32(function, &mut entries);
    }
    let mut contents = Vec::with_capacity(entries.len() + 5);
    put_var_u32(count, &mut contents);
    contents.append(&mut entries);
    // The export section comes just before the start section.
    let mut out = Vec::with_capacity(bytes.len() + 64);
    out.extend_from_slice(&bytes[..before]);
    put_section(EXPORT, &contents, &mut out);
    out.extend_from_slice(&bytes[after..start_at]);
    out.extend_from_slice(&bytes[start_range.end..]);
    Ok(Some(out))
}

/// Where the section begins whose contents begin at `contents`: one byte for its
/// kind and up to five for its length stand before them.
fn section_header(bytes: &[u8], contents: usize) -> Result<usize, FactsError> {
    let mut at = contents - 1;
    while at > 0 && bytes[at - 1] & 0x80 != 0 {
        at -= 1;
    }
    at.checked_sub(1).ok_or_else(|| FactsError("malformed module".into()))
}

fn exports_function(section: ExportSectionReader<'_>, name: &str) -> bool {
    section.into_iter().flatten().any(|export| export.kind == ExternalKind::Func && export.name == name)
}

/// The operators of a function without locals.
fn plain_operators<'a>(body: &FunctionBody<'a>) -> Option<Vec<Operator<'a>>> {
    if body.get_locals_reader().ok()?.get_count() != 0 {
        return None;
    }
    // Those that are asked for are short, but for the addresses of a large library.
    body.get_operators_reader().ok()?.into_iter().collect::<Result<_, _>>().ok()
}

/// The two functions that a function calls, if that is all it does.
fn both_calls(body: &FunctionBody<'_>) -> Option<(u32, u32)> {
    match plain_operators(body)?[..] {
        [Operator::Call { function_index: first }, Operator::Call { function_index: second }, Operator::End] => {
            Some((first, second))
        }
        _ => None,
    }
}

/// Whether a function only stores sums of globals and constants in globals, as
/// wasm-ld's `__wasm_apply_global_relocs` does.
fn only_sets_globals(body: &FunctionBody<'_>) -> bool {
    let Some(operators) = plain_operators(body) else {
        return false;
    };
    operators.iter().any(|operator| matches!(operator, Operator::GlobalSet { .. }))
        && operators.iter().all(|operator| matches!(operator,
            Operator::GlobalGet { .. } | Operator::GlobalSet { .. } | Operator::I32Const { .. }
            | Operator::I64Const { .. } | Operator::I32Add | Operator::I64Add | Operator::End))
}
