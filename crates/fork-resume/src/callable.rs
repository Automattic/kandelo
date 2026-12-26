//! Which program functions generated resume code can call, and the table
//! that hands them to it.
//!
//! Generated code copies activation bodies, so it calls what those bodies
//! call and take references to, plus the functions the resume map names
//! (the memory accessors, reference-vector getters and decoders). The
//! program exports them in `__wpk_fork_resume_functions`, in increasing
//! index order, and the map lists them, so the generator can find each
//! one's slot. Every instance of the program holds that table, so it holds
//! only these functions: a third to a half of the program's functions in
//! bash and CPython.
//!
//! The instrumenter and the shared-memory translator both compute the list
//! from the bodies they finally write, so it is exact for the code the
//! generator will copy.
use crate::map::{Accessors, Activation, Continuations};
use alloc::{borrow::Cow, collections::BTreeSet, vec::Vec};
use anyhow::{Context, Result, ensure};
use wasm_encoder::reencode::{Reencode, RoundtripReencoder, utils};
use wasm_posix_program_abi::abi;
use wasmparser::{ElementKind, ExternalKind, Operator, Parser, Payload, TypeRef};

/// Every function generated code for `activations` of `module` may call,
/// in increasing index order.
pub fn callable(
    module: &[u8],
    accessors: &Accessors,
    continuations: Option<&Continuations>,
    activations: &[Activation],
) -> Result<Vec<u32>> {
    let functions: BTreeSet<u32> = activations.iter().map(|a| a.function).collect();
    let mut called: BTreeSet<u32> = accessors.iter().copied().collect();
    if let Some(continuations) = continuations {
        called.extend(continuations.callable());
    }
    for activation in activations {
        if let Some(references) = &activation.references {
            called.insert(references.vector_get);
            for landing in &references.calls {
                called.extend(landing.slots.iter().map(|&(_, decoder)| decoder));
            }
        }
    }
    let mut imported = 0u32;
    let mut defined = 0u32;
    for payload in Parser::new(0).parse_all(module) {
        match payload? {
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    if matches!(import?.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
                        imported += 1;
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let function = imported + defined;
                defined += 1;
                if !functions.contains(&function) {
                    continue;
                }
                let mut operators = body.get_operators_reader()?;
                while !operators.eof() {
                    match operators.read()? {
                        Operator::Call { function_index }
                        | Operator::ReturnCall { function_index }
                        | Operator::RefFunc { function_index } => {
                            called.insert(function_index);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let total = imported + defined;
    ensure!(
        functions.iter().all(|&f| (imported..total).contains(&f)),
        "an on-demand activation names a function without a body"
    );
    ensure!(
        called.last().is_none_or(|&last| last < total),
        "an on-demand activation calls a function the module does not have"
    );
    Ok(called.into_iter().collect())
}

/// `module` with its `__wpk_fork_resume_functions` table holding exactly
/// `functions`, in order, and how its code moved.
pub struct Filled {
    pub bytes: Vec<u8>,
    pub moved: Moved,
}

/// How far the sections after the element section moved. Offsets relative
/// to a function body or to the Code section do not change; module
/// offsets, such as a source map's, do.
#[derive(Clone, Copy, Debug)]
pub struct Moved {
    /// Module offsets at or after this one moved by `shift` bytes.
    pub from: u64,
    pub shift: i64,
}

impl Moved {
    /// Where module offset `offset` of the input lies in the output.
    pub fn apply(self, offset: u64) -> u64 {
        if offset >= self.from {
            offset.wrapping_add_signed(self.shift)
        } else {
            offset
        }
    }
}

/// Resize the module's functions table to `functions` and replace its one
/// active element segment, in place so passive segment indices keep
/// their meaning.
pub fn fill_table(module: &[u8], functions: &[u32]) -> Result<Filled> {
    let mut imported_tables = 0u32;
    let mut table = None;
    for payload in Parser::new(0).parse_all(module) {
        match payload? {
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    if matches!(import?.ty, TypeRef::Table(_)) {
                        imported_tables += 1;
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export?;
                    if export.name == abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT {
                        ensure!(export.kind == ExternalKind::Table, "the functions export is not a table");
                        table = Some(export.index);
                    }
                }
            }
            _ => {}
        }
    }
    let table = table.with_context(|| {
        alloc::format!("module exports no {}", abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT)
    })?;
    ensure!(table >= imported_tables, "the functions table is imported");
    let count = u64::try_from(functions.len())?;
    let mut output = wasm_encoder::Module::new();
    let mut reencoder = RoundtripReencoder;
    let mut replaced = 0;
    let mut moved = None;
    for payload in Parser::new(0).parse_all(module) {
        let payload = payload?;
        match &payload {
            Payload::TableSection(reader) => {
                let mut tables = wasm_encoder::TableSection::new();
                for (index, defined) in (imported_tables..).zip(reader.clone()) {
                    let defined = defined?;
                    if index == table {
                        ensure!(
                            defined.ty.element_type == wasmparser::RefType::FUNCREF
                                && !defined.ty.table64
                                && matches!(defined.init, wasmparser::TableInit::RefNull),
                            "the functions table is not a plain 32-bit funcref table"
                        );
                        tables.table(wasm_encoder::TableType {
                            element_type: wasm_encoder::RefType::FUNCREF,
                            table64: false,
                            minimum: count,
                            maximum: Some(count),
                            shared: false,
                        });
                    } else {
                        utils::parse_table(&mut reencoder, &mut tables, defined)
                            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                    }
                }
                output.section(&tables);
                continue;
            }
            Payload::ElementSection(reader) => {
                let mut elements = wasm_encoder::ElementSection::new();
                for element in reader.clone() {
                    let element = element?;
                    if let ElementKind::Active { table_index, .. } = element.kind {
                        if table_index.unwrap_or(0) == table {
                            replaced += 1;
                            elements.active(
                                Some(table),
                                &wasm_encoder::ConstExpr::i32_const(0),
                                wasm_encoder::Elements::Functions(Cow::Borrowed(functions)),
                            );
                            continue;
                        }
                    }
                    reencoder
                        .parse_element(&mut elements, element)
                        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                }
                output.section(&elements);
                let end = reader.range().end;
                moved = Some(end);
                continue;
            }
            _ => {}
        }
        if let Some((id, range)) = payload.as_section() {
            output.section(&wasm_encoder::RawSection {
                id,
                data: &module[range],
            });
        }
    }
    ensure!(
        replaced == 1,
        "the functions table has {replaced} active element segments, expected one"
    );
    let bytes = output.finish();
    let from = u64::try_from(moved.context("module has no element section")?)?;
    let shift = i64::try_from(bytes.len())? - i64::try_from(module.len())?;
    Ok(Filled {
        bytes,
        moved: Moved { from, shift },
    })
}
