//! Assemble a generated resume module.
use crate::{
    peel,
    program::{Program, Source},
};
use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use anyhow::{Context, Result, anyhow, bail};
use wasm_encoder::{
    CodeSection, ElementSection, Elements, EntityType, ExportKind, ExportSection, Function,
    FunctionSection, GlobalType, ImportSection, Instruction, Module, NameMap, NameSection,
    TypeSection,
    reencode::{Reencode, RoundtripReencoder},
};
use wasm_posix_program_abi::abi;
use wasmparser::{BinaryReader, FunctionBody, ValType};

/// One saved frame to resume: activation `ordinal` stopped at call `call`
/// (the call ordinal saved in the frame header).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub ordinal: u32,
    pub call: u32,
}

impl Site {
    /// Debug name of this site's continuation.
    fn name(self) -> String {
        format!("resume_{}_{}", self.ordinal, self.call)
    }
}

/// A generated module. Instantiate it with the imports its
/// `WPK_FORK_RESUME_GENERATED_*` contract names and call its entry export.
pub struct Generated {
    pub bytes: Vec<u8>,
}

/// Global imported as `resume.frames`: the frame array's address.
pub(crate) const FRAMES: u32 = 0;
/// Global imported as `resume.cursor`: the address of the next frame's entry
/// in the frame array. The host sets it to the frame array's address; each
/// continuation takes its payload from there and advances it.
pub(crate) const CURSOR: u32 = 1;
/// Program globals follow the two resume globals.
const GLOBAL_BASE: u32 = 2;
/// A site whose call goes to more than one next frame tests the depth with
/// up to this many comparisons, then switches to a `br_table`.
const MAX_COMPARISONS: usize = 16;

/// Where a frame's in-flight call goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The continuation of unique site `index`.
    Site(usize),
    Leaf,
}

/// Program entities the generated code uses, imported on first use, and the
/// types it adds after the program's own.
pub(crate) struct Imports<'p> {
    program: &'p Program,
    functions: BTreeMap<u32, u32>,
    /// Program globals, after the resume globals.
    globals: BTreeMap<u32, u32>,
    tables: BTreeMap<u32, u32>,
    memories: BTreeMap<u32, u32>,
    tags: BTreeMap<u32, u32>,
    extra_types: Vec<(Vec<ValType>, Vec<ValType>)>,
    pub(crate) declared: BTreeSet<u32>,
    pub(crate) unsupported: Option<&'static str>,
}

fn allocate(map: &mut BTreeMap<u32, u32>, key: u32, base: u32) -> u32 {
    let next = base + map.len() as u32;
    *map.entry(key).or_insert(next)
}

impl<'p> Imports<'p> {
    fn new(program: &'p Program) -> Self {
        // Frame restore code reaches memory through the program's
        // accessors, so a memory is imported only for copied code that
        // addresses one.
        let memories = BTreeMap::new();
        Self {
            program,
            functions: BTreeMap::new(),
            globals: BTreeMap::new(),
            tables: BTreeMap::new(),
            memories,
            tags: BTreeMap::new(),
            extra_types: Vec::new(),
            declared: BTreeSet::new(),
            unsupported: None,
        }
    }

    /// Index of function type `params -> results`, appended after the
    /// program's types.
    pub(crate) fn function_type(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        let base = self.program.types.len() as u32;
        if let Some(index) = self
            .extra_types
            .iter()
            .position(|(p, r)| p.as_slice() == params && r.as_slice() == results)
        {
            return base + index as u32;
        }
        self.extra_types.push((params.to_vec(), results.to_vec()));
        base + self.extra_types.len() as u32 - 1
    }

    pub(crate) fn block_type(&mut self, results: &[ValType]) -> Result<wasm_encoder::BlockType> {
        Ok(match results {
            [] => wasm_encoder::BlockType::Empty,
            [ty] => wasm_encoder::BlockType::Result(self.value(*ty)?),
            many => wasm_encoder::BlockType::FunctionType(self.function_type(&[], many)),
        })
    }

    pub(crate) fn value(&mut self, ty: ValType) -> Result<wasm_encoder::ValType> {
        self.val_type(ty).map_err(|error| anyhow!("{error:?}"))
    }

    pub(crate) fn op<'a>(&mut self, op: wasmparser::Operator<'a>) -> Result<Instruction<'a>> {
        let instruction = self.instruction(op).map_err(|error| anyhow!("{error:?}"))?;
        if let Instruction::RefFunc(index) = instruction {
            self.declared.insert(index);
        }
        Ok(instruction)
    }

    fn imports(&self) -> Result<(ImportSection, u32)> {
        let program = self.program;
        let mut section = ImportSection::new();
        let module = abi::WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE;
        let mut reencode = RoundtripReencoder;
        let sorted = |map: &BTreeMap<u32, u32>| {
            let mut entries: Vec<(u32, u32)> = map.iter().map(|(&k, &v)| (v, k)).collect();
            entries.sort_unstable();
            entries
        };
        let functions = sorted(&self.functions);
        for &(_, index) in &functions {
            section.import(
                module,
                &format!("{}{index}", abi::WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX),
                EntityType::Function(program.functions[index as usize]),
            );
        }
        let error = |error| anyhow!("{error:?}");
        for (_, index) in sorted(&self.tables) {
            let ty = reencode
                .table_type(program.tables[index as usize])
                .map_err(error)?;
            section.import(
                module,
                &format!("{}{index}", abi::WPK_FORK_RESUME_TABLE_EXPORT_PREFIX),
                EntityType::Table(ty),
            );
        }
        for (_, index) in sorted(&self.memories) {
            let ty = program
                .memories
                .get(index as usize)
                .context("program has no memory")?;
            section.import(
                module,
                &format!("{}{index}", abi::WPK_FORK_RESUME_MEMORY_EXPORT_PREFIX),
                EntityType::Memory(reencode.memory_type(*ty).map_err(error)?),
            );
        }
        // The resume globals come first in the global index space.
        for (name, mutable) in [
            (abi::WPK_FORK_RESUME_GENERATED_FRAMES_IMPORT, false),
            (abi::WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT, true),
        ] {
            section.import(
                abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
                name,
                EntityType::Global(GlobalType {
                    val_type: wasm_encoder::ValType::I32,
                    mutable,
                    shared: false,
                }),
            );
        }
        for (_, index) in sorted(&self.globals) {
            let ty = reencode
                .global_type(program.globals[index as usize])
                .map_err(error)?;
            section.import(
                module,
                &format!("{}{index}", abi::WPK_FORK_RESUME_GLOBAL_EXPORT_PREFIX),
                EntityType::Global(ty),
            );
        }
        for (_, index) in sorted(&self.tags) {
            section.import(
                module,
                &format!("{}{index}", abi::WPK_FORK_RESUME_TAG_EXPORT_PREFIX),
                EntityType::Tag(wasm_encoder::TagType {
                    kind: wasm_encoder::TagKind::Exception,
                    func_type_idx: program.tags[index as usize],
                }),
            );
        }
        Ok((section, functions.len() as u32))
    }
}

impl Reencode for Imports<'_> {
    type Error = core::convert::Infallible;
    fn function_index(&mut self, f: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.functions, f, 0))
    }
    fn global_index(&mut self, g: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.globals, g, GLOBAL_BASE))
    }
    fn table_index(&mut self, t: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.tables, t, 0))
    }
    fn memory_index(&mut self, m: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.memories, m, 0))
    }
    fn tag_index(&mut self, t: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.tags, t, 0))
    }
    fn data_index(&mut self, d: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        self.unsupported
            .get_or_insert("data segment instructions in resumed code");
        Ok(d)
    }
    fn element_index(&mut self, e: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        self.unsupported
            .get_or_insert("element segment instructions in resumed code");
        Ok(e)
    }
}

/// Generate the resume module for `sites`, a saved stack from outermost to
/// innermost frame. Each continuation calls the next frame's directly; the
/// innermost calls the imported leaf, which returns the result of its
/// in-flight call. A site that recurs is one function, which picks its next
/// frame by depth only when that differs between its frames.
///
/// `source` is the program `program` was loaded from; this reads the bodies
/// of the functions on the stack from it.
pub fn generate<S: Source + ?Sized>(
    program: &Program,
    source: &S,
    sites: &[Site],
) -> Result<Generated> {
    let mut read: BTreeMap<u32, (usize, Vec<u8>)> = BTreeMap::new();
    for site in sites {
        let function = program.function_of(site.ordinal)?;
        if !read.contains_key(&function) {
            read.insert(function, program.read_body(source, site.ordinal)?);
        }
    }
    let code_of: BTreeMap<u32, FunctionBody<'_>> = read
        .iter()
        .map(|(&function, (offset, bytes))| {
            (
                function,
                FunctionBody::new(BinaryReader::new(bytes, *offset)),
            )
        })
        .collect();
    let mut imports = Imports::new(program);
    let mut bodies: Vec<(Site, peel::Continuation<'_>)> = Vec::new();
    let mut unique: BTreeMap<Site, usize> = BTreeMap::new();
    let mut chain = Vec::with_capacity(sites.len());
    for &site in sites {
        let index = match unique.get(&site) {
            Some(&index) => index,
            None => {
                let activation = program.activation(site.ordinal)?;
                let continuation = peel::continuation(
                    program,
                    &mut imports,
                    &code_of[&activation.function],
                    &activation,
                    site.call,
                )
                .with_context(|| format!("resume site {}:{}", site.ordinal, site.call))?;
                unique.insert(site, bodies.len());
                bodies.push((site, continuation));
                bodies.len() - 1
            }
        };
        chain.push(index);
    }
    if let Some(why) = imports.unsupported {
        bail!("unsupported: {why}");
    }
    let &innermost = chain.last().context("a resume needs at least one frame")?;
    let leaf_results = bodies[innermost].1.call_results.clone();
    let leaf_type = imports.function_type(&[], &leaf_results);

    // Every program function the code uses is imported by now; the leaf
    // follows them. Then come the call thunks and the continuations.
    //
    // A continuation calls program functions through thunks defined here
    // rather than calling the imports: an engine may reserve more of a
    // function's frame for an import call than for a direct call (V8's
    // Liftoff spills for the import's target and instance), and every
    // frame of the resumed stack would pay for that. The thunk's own frame
    // exists only during the call. `ref.func` and tail calls keep the
    // import, so function identity and tail position are unchanged.
    let leaf = imports.functions.len() as u32;
    let mut program_functions = vec![0u32; leaf as usize];
    for (&function, &import) in &imports.functions {
        program_functions[import as usize] = function;
    }
    let mut called = BTreeSet::new();
    for (_, body) in &bodies {
        for instruction in body.before.iter().chain(&body.after) {
            if let Instruction::Call(import) = instruction {
                called.insert(*import);
            }
        }
    }
    let thunks: BTreeMap<u32, u32> = called
        .iter()
        .enumerate()
        .map(|(position, &import)| (import, leaf + 1 + position as u32))
        .collect();
    for (_, body) in &mut bodies {
        for instruction in body.before.iter_mut().chain(body.after.iter_mut()) {
            if let Instruction::Call(import) = instruction {
                *import = thunks[import];
            }
        }
    }
    let first = leaf + 1 + thunks.len() as u32;
    let mut next: Vec<Vec<(usize, Next)>> = vec![Vec::new(); bodies.len()];
    for (depth, &index) in chain.iter().enumerate() {
        let target = match chain.get(depth + 1) {
            Some(&callee) => {
                if bodies[callee].1.results != bodies[index].1.call_results {
                    bail!(
                        "saved frame {} does not return what frame {depth} called",
                        depth + 1
                    );
                }
                Next::Site(callee)
            }
            None => Next::Leaf,
        };
        next[index].push((depth, target));
    }
    let function = |target: Next| match target {
        Next::Site(index) => first + index as u32,
        Next::Leaf => leaf,
    };
    let mut code = CodeSection::new();
    let mut functions = FunctionSection::new();
    let mut names = NameMap::new();
    for (&import, &thunk) in &thunks {
        let function = program_functions[import as usize];
        let ty = program.functions[function as usize];
        functions.function(ty);
        let mut out = Function::new([]);
        for param in 0..program.func_type(ty)?.params().len() as u32 {
            out.instruction(&Instruction::LocalGet(param));
        }
        out.instruction(&Instruction::Call(import));
        out.instruction(&Instruction::End);
        code.function(&out);
        names.append(thunk, &format!("call_{function}"));
    }
    for ((_, body), next) in bodies.iter().zip(&next) {
        functions.function(body.ty);
        let mut out = Function::new(body.locals.iter().copied());
        for instruction in &body.before {
            out.instruction(instruction);
        }
        let results = imports.block_type(&body.call_results)?;
        dispatch(&mut out, next, results, function);
        for instruction in &body.after {
            out.instruction(instruction);
        }
        code.function(&out);
    }

    let mut types = TypeSection::new();
    if let Some((offset, bytes)) = &program.type_section {
        let reader = wasmparser::TypeSectionReader::new(BinaryReader::new(bytes, *offset))?;
        RoundtripReencoder
            .parse_type_section(&mut types, reader)
            .map_err(|error| anyhow!("{error:?}"))?;
    }
    let extra = core::mem::take(&mut imports.extra_types);
    for (params, results) in &extra {
        let params = params
            .iter()
            .map(|&ty| imports.value(ty))
            .collect::<Result<Vec<_>>>()?;
        let results = results
            .iter()
            .map(|&ty| imports.value(ty))
            .collect::<Result<Vec<_>>>()?;
        types.ty().function(params, results);
    }

    let (mut import_section, function_imports) = imports.imports()?;
    debug_assert_eq!(function_imports, leaf);
    import_section.import(
        abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
        abi::WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
        EntityType::Function(leaf_type),
    );
    let mut export_section = ExportSection::new();
    export_section.export(
        abi::WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT,
        ExportKind::Func,
        first + chain[0] as u32,
    );
    // Name the continuations so engine stack traces show the frames.
    for (index, (site, _)) in bodies.iter().enumerate() {
        names.append(first + index as u32, &site.name());
    }
    let mut name_section = NameSection::new();
    name_section.functions(&names);

    let mut module = Module::new();
    module.section(&types);
    module.section(&import_section);
    module.section(&functions);
    module.section(&export_section);
    if !imports.declared.is_empty() {
        let mut elements = ElementSection::new();
        let list: Vec<u32> = imports.declared.iter().copied().collect();
        elements.declared(Elements::Functions(Cow::Owned(list)));
        module.section(&elements);
    }
    module.section(&code);
    module.section(&name_section);
    Ok(Generated {
        bytes: module.finish(),
    })
}

/// Call the next frame for a site whose frames are at the depths in `next`.
/// The prologue has advanced the cursor to the entry after this frame's, so
/// `cursor - frames` is four times the next frame's depth.
fn dispatch(
    out: &mut Function,
    next: &[(usize, Next)],
    results: wasm_encoder::BlockType,
    function: impl Fn(Next) -> u32,
) {
    // The most common target is the default.
    let mut targets: Vec<(Next, usize)> = Vec::new();
    for &(_, target) in next {
        match targets.iter_mut().find(|(known, _)| *known == target) {
            Some((_, count)) => *count += 1,
            None => targets.push((target, 1)),
        }
    }
    let default = targets
        .iter()
        .max_by_key(|&&(_, count)| count)
        .map(|&(target, _)| target)
        .expect("a site has at least one frame");
    let exceptions: Vec<(usize, Next)> = next
        .iter()
        .copied()
        .filter(|&(_, target)| target != default)
        .collect();
    let offset = |out: &mut Function| {
        out.instruction(&Instruction::GlobalGet(CURSOR));
        out.instruction(&Instruction::GlobalGet(FRAMES));
        out.instruction(&Instruction::I32Sub);
    };
    if exceptions.len() <= MAX_COMPARISONS {
        for &(depth, target) in &exceptions {
            offset(out);
            out.instruction(&Instruction::I32Const(4 * (depth as i32 + 1)));
            out.instruction(&Instruction::I32Eq);
            out.instruction(&Instruction::If(results));
            out.instruction(&Instruction::Call(function(target)));
            out.instruction(&Instruction::Else);
        }
        out.instruction(&Instruction::Call(function(default)));
        for _ in &exceptions {
            out.instruction(&Instruction::End);
        }
        return;
    }
    // block $done (result R) { block $t[n-1] { ... block $t[0] {
    //   br_table on depth } call t[0]; br $done } ... call t[n-1] }
    let lowest = next.iter().map(|&(depth, _)| depth).min().unwrap_or(0);
    let highest = next.iter().map(|&(depth, _)| depth).max().unwrap_or(0);
    let label = |target: Next| {
        targets
            .iter()
            .position(|&(known, _)| known == target)
            .expect("every target is listed") as u32
    };
    let mut table = vec![label(default); highest - lowest + 1];
    for &(depth, target) in next {
        table[depth - lowest] = label(target);
    }
    out.instruction(&Instruction::Block(results));
    for _ in &targets {
        out.instruction(&Instruction::Block(wasm_encoder::BlockType::Empty));
    }
    offset(out);
    out.instruction(&Instruction::I32Const(2));
    out.instruction(&Instruction::I32ShrU);
    out.instruction(&Instruction::I32Const(lowest as i32 + 1));
    out.instruction(&Instruction::I32Sub);
    out.instruction(&Instruction::BrTable(Cow::Owned(table), label(default)));
    for (position, &(target, _)) in targets.iter().enumerate() {
        out.instruction(&Instruction::End);
        out.instruction(&Instruction::Call(function(target)));
        out.instruction(&Instruction::Br((targets.len() - 1 - position) as u32));
    }
    out.instruction(&Instruction::End);
}
