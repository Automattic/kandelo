//! What the polls need to know of the whole program.

use std::collections::{HashMap, HashSet};

use retirement_checks::graph::{self, Calls};
use wasm_posix_program_abi::program_extensions::{signal_poll_v1, syscall_submit_v1, syscall_submit_v2};
use wasmparser::{
    Catch, CompositeInnerType, ExternalKind, FunctionBody, KnownCustom, Name, Operator, Parser, Payload,
    TypeRef, ValType,
};

/// The tag that carries a `longjmp`, and the function that a `setjmp` calls.
const LONGJMP_TAG: &str = "__c_longjmp";
const SETJMP: &str = "__wasm_setjmp";

pub(crate) struct Scanned {
    pub dwarf: bool,
    pub memory64: bool,
    /// `env.__channel_base`.
    pub channel: u32,
    /// `__kandelo_signal_poll`.
    pub poll: u32,
    pub imported_functions: u32,
    /// Parameter count of each type; 0 for one that is not a function type.
    pub params: Vec<u32>,
    /// What each function the program defines gets.
    pub functions: Vec<Function>,
    pub names: HashMap<u32, String>,
    pub longjmp_tag: Option<u32>,
}

pub(crate) struct Function {
    pub params: u32,
    /// It gets no polls.
    pub excluded: bool,
    /// It calls `setjmp`.
    pub sets_jump: bool,
    /// Whether to poll before each direct call outside its loops that may
    /// close a cycle, in order.
    pub checked: Vec<bool>,
}

/// The calls of one body.
#[derive(Default)]
struct Body {
    /// Every direct call.
    callees: Vec<u32>,
    /// Those outside loops.
    outside: Vec<u32>,
    catches_longjmp: bool,
}

pub(crate) fn scan(module: &[u8]) -> Result<Scanned, String> {
    let mut params = Vec::new();
    let mut types = Vec::new();
    let mut bodies = Vec::new();
    let mut names = HashMap::new();
    let (mut functions, mut globals, mut tags) = (0u32, 0u32, 0u32);
    let (mut memory64, mut channel, mut poll, mut start, mut longjmp_tag) = (None, None, None, None, None);
    let mut submits = HashSet::new();
    let mut dwarf = false;
    for payload in Parser::new(0).parse_all(module) {
        match payload.map_err(text)? {
            Payload::TypeSection(reader) => {
                for group in reader {
                    for ty in group.map_err(text)?.into_types() {
                        params.push(match ty.composite_type.inner {
                            CompositeInnerType::Func(function) => function.params().len() as u32,
                            _ => 0,
                        });
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    let import = import.map_err(text)?;
                    match import.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => {
                            if [syscall_submit_v1::MODULE, syscall_submit_v2::MODULE].contains(&import.module) {
                                submits.insert(functions);
                            }
                            functions += 1;
                        }
                        TypeRef::Global(global) => {
                            if (import.module, import.name) == ("env", "__channel_base") {
                                channel = Some((globals, global.content_type));
                            }
                            globals += 1;
                        }
                        TypeRef::Memory(memory) => {
                            memory64.get_or_insert(memory.memory64);
                        }
                        TypeRef::Tag(_) => {
                            if import.name == LONGJMP_TAG {
                                longjmp_tag = Some(tags);
                            }
                            tags += 1;
                        }
                        TypeRef::Table(_) => {}
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for ty in reader {
                    types.push(ty.map_err(text)?);
                }
            }
            Payload::MemorySection(reader) => {
                for memory in reader {
                    memory64.get_or_insert(memory.map_err(text)?.memory64);
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.map_err(text)?;
                    if export.kind == ExternalKind::Func && export.name == signal_poll_v1::POLL {
                        poll = Some(export.index);
                    }
                }
            }
            Payload::StartSection { func, .. } => start = Some(func),
            Payload::CodeSectionEntry(body) => bodies.push(read_body(&body, longjmp_tag)?),
            Payload::CustomSection(section) => {
                dwarf |= stack_check::is_dwarf(section.name());
                if section.name() == "linking" || section.name().starts_with("reloc.") {
                    return Err("signal polls apply to a linked program, not to a relocatable object".into());
                }
                if let KnownCustom::Name(reader) = section.as_known() {
                    for name in reader {
                        // Names are only for messages, and to find `setjmp`.
                        let Ok(Name::Function(map)) = name else { continue };
                        for naming in map.into_iter().flatten() {
                            names.insert(naming.index, naming.name.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let memory64 = memory64.ok_or("the program has no memory")?;
    let (channel, ty) = channel.ok_or("the program does not import env.__channel_base: it was linked without libc")?;
    if ty != if memory64 { ValType::I64 } else { ValType::I32 } {
        return Err("env.__channel_base is not an address".into());
    }
    let poll = poll.ok_or_else(|| format!("the program does not export {}", signal_poll_v1::POLL))?;
    if types.len() != bodies.len() {
        return Err("the function and code sections differ in length".into());
    }

    let setjmp = names.iter().find(|(_, name)| *name == SETJMP).map(|(&index, _)| index);
    let mut excluded = HashSet::from([poll]);
    excluded.extend(start);
    for (index, body) in bodies.iter().enumerate() {
        if body.callees.iter().any(|callee| submits.contains(callee)) {
            excluded.insert(functions + index as u32);
            excluded.extend(&body.callees);
        }
    }

    let mut calls = Calls::default();
    for body in &bodies {
        calls.calls.extend(body.outside.iter().filter_map(|callee| callee.checked_sub(functions)));
        calls.ends.push(calls.calls.len() as u32);
    }
    if calls.calls.iter().any(|&callee| callee as usize >= bodies.len()) {
        return Err("the program calls a function it does not have".into());
    }
    let mut checked = graph::checked(&calls).into_iter();
    let imported_functions = functions;
    let functions = bodies
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let closing = body.outside.iter().filter_map(|callee| callee.checked_sub(functions));
            let closing = closing.filter(|&callee| graph::may_close_a_cycle(index, callee as usize)).count();
            Ok(Function {
                params: *params.get(types[index] as usize).ok_or("a function has no type")?,
                excluded: excluded.contains(&(functions + index as u32)),
                sets_jump: body.catches_longjmp || setjmp.is_some_and(|setjmp| body.callees.contains(&setjmp)),
                checked: checked.by_ref().take(closing).collect(),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Scanned {
        dwarf,
        memory64,
        channel,
        poll,
        imported_functions,
        params,
        functions,
        names,
        longjmp_tag,
    })
}

fn read_body(body: &FunctionBody<'_>, longjmp_tag: Option<u32>) -> Result<Body, String> {
    let mut read = Body::default();
    // Whether each open block is a loop, and how many are.
    let (mut blocks, mut loops) = (Vec::new(), 0u32);
    let mut reader = body.get_operators_reader().map_err(text)?;
    while !reader.eof() {
        match reader.read().map_err(text)? {
            Operator::Loop { .. } => {
                blocks.push(true);
                loops += 1;
            }
            Operator::TryTable { try_table } => {
                read.catches_longjmp |= catches(&try_table.catches, longjmp_tag);
                blocks.push(false);
            }
            Operator::Catch { tag_index } => read.catches_longjmp |= Some(tag_index) == longjmp_tag,
            Operator::Block { .. } | Operator::If { .. } | Operator::Try { .. } => blocks.push(false),
            Operator::End | Operator::Delegate { .. } => loops -= u32::from(blocks.pop() == Some(true)),
            Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
                read.callees.push(function_index);
                if loops == 0 {
                    read.outside.push(function_index);
                }
            }
            _ => {}
        }
    }
    Ok(read)
}

/// Whether a `longjmp` that leaves the block arrives at one of `catches`.
pub(crate) fn catches(catches: &[Catch], longjmp_tag: Option<u32>) -> bool {
    catches.iter().any(|catch| is_longjmp(catch, longjmp_tag))
}

pub(crate) fn is_longjmp(catch: &Catch, longjmp_tag: Option<u32>) -> bool {
    match *catch {
        Catch::One { tag, .. } | Catch::OneRef { tag, .. } => Some(tag) == longjmp_tag,
        Catch::All { .. } | Catch::AllRef { .. } => false,
    }
}

pub(crate) fn text(error: wasmparser::BinaryReaderError) -> String {
    error.to_string()
}
