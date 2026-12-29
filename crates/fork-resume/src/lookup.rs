//! The function through which a program hands out its functions by index.
//!
//! A forked child gets function references as (module, function index), and
//! generated resume code imports the functions it calls. Both ask the
//! program's `fork_functions_v1::LOOKUP` export, which returns the function
//! with that index in the program's function index space, or null past the
//! end.
//!
//! WHY code and not a table: an engine fills a table in every instance, and
//! each thread and forked child of a program is one. LLVM's library has
//! 150,000 functions, so a table of them cost each thread megabytes and
//! milliseconds, although few threads ever fork. Code is shared by every
//! instance and compiled when it first runs.
//!
//! WHY in parts: engines compile a function whole. The export picks one of
//! about √n part functions, which return about √n functions each, so a
//! lookup compiles only two small functions.
use alloc::{borrow::Cow, vec::Vec};
use anyhow::{Context, Result, ensure};
use wasm_encoder::reencode::{Reencode, RoundtripReencoder};
use wasm_encoder::{BlockType, CodeSection, Elements, Function, HeapType, Instruction as I};
use wasm_posix_program_abi::program_extensions::fork_functions_v1 as v1;
use wasmparser::{ExternalKind, Operator, Parser, Payload, TypeRef};

/// Fewer functions than this in a part save nothing.
const SMALLEST_PART: u32 = 64;

/// The part functions followed by the export's function, which have
/// consecutive indices and the type `(i32) -> funcref`.
#[derive(Clone, Copy, Debug)]
pub struct Lookup {
    /// It returns the functions below this index.
    total: u32,
    parts: u32,
    first_part: u32,
}

impl Lookup {
    /// A lookup of `total` functions whose first function gets index
    /// `first_part`.
    pub fn new(total: u32, first_part: u32) -> Self {
        let part = (total.isqrt() + 1).max(SMALLEST_PART);
        Self {
            total,
            parts: total.div_ceil(part),
            first_part,
        }
    }
    /// How many functions it consists of.
    pub fn functions(&self) -> u32 {
        self.parts + 1
    }
    /// The index of the function to export.
    pub fn entry(&self) -> u32 {
        self.first_part + self.parts
    }
    /// The functions it returns. Their references must be declared in an
    /// element segment.
    pub fn returned(&self) -> core::ops::Range<u32> {
        0..self.total
    }
    /// How many functions each part returns.
    fn part(&self) -> u32 {
        self.total.div_ceil(self.parts.max(1)).max(1)
    }
    /// The body of its function `ordinal`.
    pub fn body(&self, ordinal: u32) -> Function {
        let part = self.part() as i32;
        if ordinal == self.parts {
            return switch(self.parts, I::I32DivU, part, |body, part| {
                body.instruction(&I::LocalGet(0));
                body.instruction(&I::Call(self.first_part + part));
            });
        }
        let first = ordinal * self.part();
        let count = self.part().min(self.total - first);
        switch(count, I::I32RemU, part, |body, at| {
            body.instruction(&I::RefFunc(first + at));
        })
    }
}

/// `(i32) -> funcref`: divide the argument by `part` with `divide` and run
/// the arm with that number, or return null when there are fewer than that.
fn switch(arms: u32, divide: I<'static>, part: i32, arm: impl Fn(&mut Function, u32)) -> Function {
    let mut body = Function::new([]);
    for _ in 0..=arms {
        body.instruction(&I::Block(BlockType::Empty));
    }
    body.instruction(&I::LocalGet(0));
    body.instruction(&I::I32Const(part));
    body.instruction(&divide);
    let labels: Vec<u32> = (0..arms).collect();
    body.instruction(&I::BrTable(Cow::Owned(labels), arms));
    for index in 0..arms {
        body.instruction(&I::End);
        arm(&mut body, index);
        body.instruction(&I::Return);
    }
    body.instruction(&I::End);
    body.instruction(&I::RefNull(HeapType::FUNC));
    body.instruction(&I::End);
    body
}

/// `module`, whose functions a translation renumbered, with a lookup that
/// returns its functions by their present index.
pub fn renumber(module: &[u8]) -> Result<Vec<u8>> {
    let mut imported = 0u32;
    let mut bodies = Vec::new();
    let mut entry = None;
    for payload in Parser::new(0).parse_all(module) {
        match payload? {
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    if matches!(import?.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
                        imported += 1;
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export?;
                    if export.name == v1::LOOKUP {
                        ensure!(
                            export.kind == ExternalKind::Func,
                            "{} is not a function",
                            v1::LOOKUP
                        );
                        entry = Some(export.index);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => bodies.push(body),
            _ => {}
        }
    }
    let entry = entry.with_context(|| alloc::format!("module exports no {}", v1::LOOKUP))?;
    // The export calls its parts in order, and they precede it. A translation
    // may have added calls to functions of its own, which follow.
    let mut parts = Vec::new();
    let own = entry
        .checked_sub(imported)
        .and_then(|defined| bodies.get(defined as usize))
        .context("the function lookup has no body")?;
    for operator in own.get_operators_reader()? {
        if let Operator::Call { function_index } = operator?
            && function_index < entry
        {
            parts.push(function_index);
        }
    }
    let first_part = *parts.first().context("the function lookup has no parts")?;
    ensure!(
        first_part >= imported && parts.iter().copied().eq(first_part..entry),
        "the parts of the function lookup do not precede it"
    );
    let lookup = Lookup {
        total: imported + u32::try_from(bodies.len())?,
        parts: entry - first_part,
        first_part,
    };
    let mut output = wasm_encoder::Module::new();
    let mut reencoder = RoundtripReencoder;
    for payload in Parser::new(0).parse_all(module) {
        let payload = payload?;
        match &payload {
            Payload::ElementSection(reader) => {
                let mut elements = wasm_encoder::ElementSection::new();
                for element in reader.clone() {
                    reencoder
                        .parse_element(&mut elements, element?)
                        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                }
                let functions: Vec<u32> = lookup.returned().collect();
                elements.declared(Elements::Functions(Cow::Owned(functions)));
                output.section(&elements);
                continue;
            }
            Payload::CodeSectionStart { .. } => {
                let mut code = CodeSection::new();
                for (function, body) in (imported..).zip(&bodies) {
                    match function.checked_sub(lookup.first_part) {
                        Some(ordinal) if ordinal < lookup.functions() => {
                            code.function(&lookup.body(ordinal));
                        }
                        _ => {
                            code.raw(body.as_bytes());
                        }
                    }
                }
                output.section(&code);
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
    Ok(output.finish())
}
