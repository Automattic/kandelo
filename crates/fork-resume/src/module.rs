//! Assemble a generated resume module.
use crate::{peel, program::Program};
use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec::Vec,
};
use anyhow::{Context, Result, anyhow, bail};
use wasm_encoder::{
    CodeSection, ElementSection, Elements, EntityType, ExportKind, ExportSection, Function,
    FunctionSection, ImportSection, Instruction, Module, RefType, TableType, TypeSection,
    reencode::{Reencode, RoundtripReencoder},
};
use wasm_posix_program_abi::abi;
use wasmparser::ValType;

/// One saved frame to resume: activation `ordinal` stopped at call `call`
/// (the call ordinal saved in the frame header).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub ordinal: u32,
    pub call: u32,
}

impl Site {
    /// Export name of this site's continuation.
    pub fn export_name(self) -> String {
        format!("c{}_{}", self.ordinal, self.call)
    }
}

/// A generated module. Instantiate it with the imports its
/// `WPK_FORK_RESUME_GENERATED_*` contract names, then put each site's
/// continuation in the resume table at its frame depth.
pub struct Generated {
    pub bytes: Vec<u8>,
    /// Export name of each requested site's continuation, in request order.
    pub exports: Vec<String>,
}

/// Program entities the generated code uses, imported on first use, and the
/// types it adds after the program's own.
pub(crate) struct Imports<'p, 'a> {
    program: &'p Program<'a>,
    functions: BTreeMap<u32, u32>,
    globals: BTreeMap<u32, u32>,
    /// Program tables; index 0 of the generated module is the resume table.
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

impl<'p, 'a> Imports<'p, 'a> {
    fn new(program: &'p Program<'a>) -> Self {
        let mut memories = BTreeMap::new();
        // Frame restore code addresses program memory 0 as memory 0.
        memories.insert(0, 0);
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

    pub(crate) fn op(&mut self, op: wasmparser::Operator<'a>) -> Result<Instruction<'a>> {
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
        section.import(
            abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
            abi::WPK_FORK_RESUME_GENERATED_TABLE_IMPORT,
            EntityType::Table(TableType {
                element_type: RefType::FUNCREF,
                table64: false,
                minimum: 0,
                maximum: None,
                shared: false,
            }),
        );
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

impl Reencode for Imports<'_, '_> {
    type Error = core::convert::Infallible;
    fn function_index(&mut self, f: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.functions, f, 0))
    }
    fn global_index(&mut self, g: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.globals, g, 0))
    }
    fn table_index(&mut self, t: u32) -> Result<u32, wasm_encoder::reencode::Error> {
        Ok(allocate(&mut self.tables, t, 1))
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

/// Generate continuations for `sites`, a saved stack from outermost to
/// innermost frame. With `leaf`, also define the leaf thunk
/// `(param i32 i32) (result R)`, where `R` is the result of the innermost
/// frame's in-flight call; the thunk calls the imported leaf function.
pub fn generate(program: &Program<'_>, sites: &[Site], leaf: bool) -> Result<Generated> {
    let mut imports = Imports::new(program);
    let mut bodies: Vec<(u32, Function)> = Vec::with_capacity(sites.len() + 1);
    let mut exports = Vec::with_capacity(sites.len());
    let mut seen: BTreeMap<Site, (usize, Vec<ValType>)> = BTreeMap::new();
    let mut innermost_results = None;
    for &site in sites {
        let name = site.export_name();
        exports.push(name.clone());
        if let Some(&(_, ref results)) = seen.get(&site) {
            innermost_results = Some(results.clone());
            continue;
        }
        let activation = program.activation(site.ordinal)?;
        let continuation = peel::continuation(program, &mut imports, activation, site.call)
            .with_context(|| format!("resume site {}:{}", site.ordinal, site.call))?;
        innermost_results = Some(continuation.call_results.clone());
        seen.insert(site, (bodies.len(), continuation.call_results));
        bodies.push((continuation.ty, continuation.body));
    }
    if let Some(why) = imports.unsupported {
        bail!("unsupported: {why}");
    }
    let leaf_thunk = if leaf {
        let results = innermost_results.context("a leaf needs at least one frame")?;
        let import_ty = imports.function_type(&[], &results);
        let ty = imports.function_type(&[ValType::I32, ValType::I32], &results);
        Some((import_ty, ty))
    } else {
        None
    };

    let mut types = TypeSection::new();
    if let Some(range) = program.type_section.clone() {
        let reader = wasmparser::TypeSectionReader::new(wasmparser::BinaryReader::new(
            &program.bytes[range.clone()],
            range.start,
        ))?;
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

    let (mut import_section, mut function_imports) = imports.imports()?;
    let leaf_import = leaf_thunk.map(|(import_ty, _)| {
        import_section.import(
            abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
            abi::WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
            EntityType::Function(import_ty),
        );
        function_imports += 1;
        function_imports - 1
    });

    let mut functions = FunctionSection::new();
    let mut code = CodeSection::new();
    let mut export_section = ExportSection::new();
    for (ty, body) in &bodies {
        functions.function(*ty);
        code.function(body);
    }
    for (&site, &(index, _)) in &seen {
        export_section.export(
            &site.export_name(),
            ExportKind::Func,
            function_imports + index as u32,
        );
    }
    if let (Some((_, ty)), Some(import)) = (leaf_thunk, leaf_import) {
        functions.function(ty);
        let mut thunk = Function::new([]);
        thunk.instruction(&Instruction::Call(import));
        thunk.instruction(&Instruction::End);
        code.function(&thunk);
        export_section.export(
            abi::WPK_FORK_RESUME_GENERATED_LEAF_EXPORT,
            ExportKind::Func,
            function_imports + bodies.len() as u32,
        );
    }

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
    Ok(Generated {
        bytes: module.finish(),
        exports,
    })
}
