//! Opt-in memory32 address translation for trusted process groups.
use anyhow::{Context, Result, bail, ensure};
use std::{borrow::Cow, collections::BTreeMap};
use wasm_encoder::{
    self as enc, Encode, Instruction as I, ValType as V,
    reencode::{self, Reencode},
};
use wasmparser::{self as p, Operator as O, Parser, Payload};

use sha2::{Digest, Sha256};

mod page_cache;

use wasm_posix_program_abi::abi;
use wasm_posix_program_abi::program_extensions::{
    memory_group_growth_v1 as growth, memory_group_v3 as layout,
};

mod resume;
pub const ARTIFACT_SECTION: &str = layout::SECTION;
pub const EXTENSION_MODULE: &str = layout::MODULE;
pub const EXTENSION_IMPORT: &str = layout::IMPORT;

type E = reencode::Error<anyhow::Error>;
type R<T> = std::result::Result<T, E>;
fn error(message: &str) -> E {
    E::UserError(anyhow::anyhow!("{message}"))
}
fn val(t: p::ValType) -> V {
    reencode::RoundtripReencoder
        .val_type(t)
        .expect("roundtrip source value type")
}

#[derive(Default)]
struct Shape {
    types: Vec<p::FuncType>,
    functions: Vec<u32>,
    imported_functions: u32,
    function_imports: Vec<(String, String)>,
    imported_tables: u32,
    globals: u32,
    exports: BTreeMap<String, (p::ExternalKind, u32)>,
    initial: u64,
    maximum: u64,
    memories: u32,
    data: u32,
    data_lengths: Vec<u32>,
    active: Vec<(u32, u32, u32)>,
    start: Option<u32>,
}
fn scan(bytes: &[u8]) -> Result<Shape> {
    let mut s = Shape::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::TypeSection(ts) => {
                for t in ts.into_iter_err_on_gc_types() {
                    let t = t?;
                    s.types.push(t);
                }
            }
            Payload::ImportSection(is) => {
                for import in is.into_imports() {
                    let import = import?;
                    ensure!(
                        !import.module.starts_with("kandelo_vm"),
                        "already virtualized input"
                    );
                    match import.ty {
                        p::TypeRef::Func(t) => {
                            s.functions.push(t);
                            s.imported_functions += 1;
                            s.function_imports
                                .push((import.module.into(), import.name.into()));
                        }
                        p::TypeRef::Global(_) => s.globals += 1,
                        p::TypeRef::Table(_) => s.imported_tables += 1,
                        p::TypeRef::Memory(m) => {
                            ensure!(
                                !m.memory64 && m.page_size_log2.is_none(),
                                "only memory32 with standard pages is admitted"
                            );
                            ensure!(
                                import.module == "env" && import.name == "memory",
                                "expected env.memory"
                            );
                            s.memories += 1;
                            s.initial = m.initial;
                            s.maximum = m.maximum.unwrap_or(65536);
                        }
                        _ => {}
                    }
                }
            }
            Payload::MemorySection(_) => {
                bail!("defined memories are not yet admitted; link with --import-memory")
            }
            Payload::FunctionSection(fs) => {
                for t in fs {
                    s.functions.push(t?);
                }
            }
            Payload::GlobalSection(gs) => s.globals += gs.count(),
            Payload::ExportSection(es) => {
                for e in es {
                    let e = e?;
                    ensure!(
                        ![
                            "__vm_root",
                            "__vm_scratch",
                            "__vm_replica",
                            "__vm_checkpoint",
                            "__vm_worker_wait32",
                            "__vm_initialize",
                            "__vm_host_span",
                            "__vm_side_initialize",
                        ]
                        .contains(&e.name),
                        "reserved VM export {}",
                        e.name
                    );
                    s.exports.insert(e.name.into(), (e.kind, e.index));
                }
            }
            Payload::StartSection { func, .. } => s.start = Some(func),
            Payload::DataSection(ds) => {
                for (index, d) in ds.into_iter().enumerate() {
                    let d = d?;
                    s.data += 1;
                    s.data_lengths.push(d.data.len().try_into()?);
                    if let p::DataKind::Active {
                        memory_index,
                        offset_expr,
                    } = d.kind
                    {
                        ensure!(memory_index == 0, "multiple memories are not admitted");
                        let mut ops = offset_expr.get_operators_reader();
                        let O::I32Const { value } = ops.read()? else {
                            bail!("nonconstant active-data offset is not yet admitted")
                        };
                        ensure!(
                            matches!(ops.read()?, O::End) && ops.eof(),
                            "extended data initializer is not yet admitted"
                        );
                        s.active
                            .push((index as u32, value as u32, d.data.len().try_into()?));
                    }
                }
            }
            _ => {}
        }
    }
    ensure!(
        s.memories == 1,
        "expected exactly one imported process memory"
    );
    Ok(s)
}

// The supported SDK entry accepts an already linked, current-contract program.
// Research entry points remain available separately; they cannot admit an old
// executable by attaching a new ABI digest to it.
pub fn check_sdk_input(bytes: &[u8], digest: &str) -> Result<()> {
    check_sdk_input_kind(bytes, digest, false)
}

fn check_sdk_input_kind(bytes: &[u8], digest: &str, side_module: bool) -> Result<()> {
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a 32-byte ABI contract digest"
    );
    let expected = (0..32)
        .map(|i| u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    p::Validator::new_with_features(p::WasmFeatures::all()).validate_all(bytes)?;
    ensure!(
        wasm_artifact::read_abi_version(bytes) == Some(wasm_posix_program_abi::ABI_VERSION as i32),
        "input must declare the current program ABI"
    );
    let mut contracts = 0;
    let mut dylink_sections = 0u32;
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::CustomSection(section) = payload? {
            match section.name() {
                "kandelo.abi.contract" => {
                    contracts += 1;
                    ensure!(
                        section.data() == expected,
                        "stale ABI contract; rebuild the input"
                    );
                }
                "kandelo.common-memory.prototype" | ARTIFACT_SECTION => {
                    bail!("already virtualized input")
                }
                "linking" => bail!(
                    "grouped translation requires a linked executable, not a relocatable object"
                ),
                "dylink" | "dylink.0" => {
                    if side_module {
                        dylink_sections += 1;
                    } else {
                        bail!(
                            "grouped translation requires a linked executable, not a side module or object"
                        );
                    }
                }
                _ => {}
            }
        }
    }
    ensure!(
        contracts == 1,
        "expected exactly one current kandelo.abi.contract section; rebuild through the SDK"
    );
    if side_module {
        ensure!(
            dylink_sections == 1,
            "grouped side-module translation requires exactly one dylink.0 or dylink section"
        );
    }
    scan(bytes)?;
    Ok(())
}

struct Access {
    name: &'static str,
    memarg: p::MemArg,
    values: Vec<V>,
    write: bool,
    atomic: bool,
    rights: u32,
    result: Option<V>,
}
fn classify(name: &'static str, memarg: p::MemArg) -> Result<Access> {
    ensure!(memarg.memory == 0, "multiple memories are not admitted");
    let atomic = name.contains("Atomic");
    let write = name.contains("Store") || name.contains("Rmw");
    let value_type = if name.starts_with("I64") {
        V::I64
    } else if name.starts_with("F32") {
        V::F32
    } else if name.starts_with("F64") {
        V::F64
    } else if name.starts_with("V128") {
        V::V128
    } else {
        V::I32
    };
    let values = if name == "MemoryAtomicWait32" {
        vec![V::I32, V::I64]
    } else if name == "MemoryAtomicWait64" {
        vec![V::I64, V::I64]
    } else if name == "MemoryAtomicNotify" {
        vec![V::I32]
    } else if name.contains("Cmpxchg") {
        vec![value_type, value_type]
    } else if write || name.ends_with("Lane") {
        vec![value_type]
    } else {
        vec![]
    };
    ensure!(
        name.contains("Load") || write || name.starts_with("MemoryAtomic"),
        "unclassified memory operation {name}"
    );
    Ok(Access {
        name,
        memarg,
        values,
        write,
        atomic,
        result: if write && !name.contains("Rmw") {
            None
        } else if name.starts_with("MemoryAtomic") {
            Some(V::I32)
        } else {
            Some(value_type)
        },
        rights: if name.contains("Rmw") {
            3
        } else if write {
            2
        } else {
            1
        },
    })
}
macro_rules! capture {
    ($name:expr, memarg => $m:expr $(, $rest:ident => $value:expr)*) => {
        Some(classify($name, *$m))
    };
    ($name:expr $(, $rest:ident => $value:expr)*) => {
        None
    };
}
macro_rules! accesses {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        fn access(op: &O<'_>) -> Option<Result<Access>> {
            match op { $(O::$op $({ $($arg),* })? => {
                $( $(let _ = $arg;)* )?
                capture!(stringify!($op) $(, $($arg => $arg),*)?)
            },)* _ => None }
        }
    }
}
p::for_each_operator!(accesses);

/// Page-cache fills: read (rights 1) or write (rights 2), widths 1 to 16.
const FILLS: u32 = 10;
fn fill_index(rights: u32, width: u64) -> u32 {
    (rights - 1) * 5 + width.trailing_zeros()
}
/// An empty page-cache slot's tag: no zero-extended i32 address a has
/// a - tag <= PAGE as unsigned 64-bit values.
const CACHE_EMPTY: i64 = 1 << 32;
struct ZeroOffset;
impl Reencode for ZeroOffset {
    type Error = anyhow::Error;
    fn mem_arg(&mut self, mut m: p::MemArg) -> R<enc::MemArg> {
        m.offset = 0;
        reencode::utils::mem_arg(self, m)
    }
}
struct AccessWrapper {
    access: Access,
    instruction: Vec<u8>,
}
fn operation_key(op: O<'_>) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    // The effective offset is an internal i64 argument, rather than a new
    // function body for every field offset in a large linked program.
    ZeroOffset
        .instruction(op)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .encode(&mut bytes);
    Ok(bytes)
}
fn collect_wrappers(source: &[u8]) -> Result<(Vec<AccessWrapper>, BTreeMap<Vec<u8>, u32>)> {
    let mut wrappers = Vec::new();
    let mut indices = BTreeMap::new();
    for payload in Parser::new(0).parse_all(source) {
        if let Payload::CodeSectionEntry(body) = payload? {
            let mut ops = body.get_operators_reader()?;
            while !ops.eof() {
                let op = ops.read()?;
                if let Some(access) = access(&op) {
                    let access = access?;
                    let key = operation_key(op.clone())?;
                    if indices.contains_key(&key) {
                        continue;
                    }
                    let mut instruction = Vec::new();
                    ZeroOffset
                        .instruction(op)
                        .map_err(|e| anyhow::anyhow!("{e}"))?
                        .encode(&mut instruction);
                    indices.insert(key, wrappers.len() as u32);
                    wrappers.push(AccessWrapper {
                        access,
                        instruction,
                    });
                }
            }
        }
    }
    Ok((wrappers, indices))
}
struct Helper<'a> {
    bytes: &'a [u8],
    shape: Shape,
    type_base: u32,
    function_base: u32,
    growth_index: u32,
}
impl Reencode for Helper<'_> {
    type Error = anyhow::Error;
    fn type_index(&mut self, t: u32) -> R<u32> {
        Ok(self.type_base + t)
    }
    fn function_index(&mut self, f: u32) -> R<u32> {
        Ok(if f == 0 {
            self.growth_index
        } else {
            self.function_base + f
        })
    }
    fn global_index(&mut self, _: u32) -> R<u32> {
        Err(error(
            "helper code must not use module globals or a C shadow stack",
        ))
    }
}
/// Local indices of a function's page-cache state (see `cached_access`).
struct Cache<F: Fn(V) -> u32> {
    /// The temporary holding an access's value operand, by type.
    value: F,
    base: u32,
    filled: u32,
    /// First tag (i64) and first delta (i32) local, one per slot.
    tag: u32,
    delta: u32,
}
struct Rewrite<'a> {
    source: Shape,
    helper: Helper<'a>,
    types_done: bool,
    functions_done: bool,
    globals_done: bool,
    exports_done: bool,
    data_count_done: bool,
    counts: BTreeMap<String, u64>,
    wrappers: Vec<AccessWrapper>,
    wrapper_indices: BTreeMap<Vec<u8>, u32>,
    stop_polls: usize,
    side_module: bool,
    /// On-demand fork resume: what the resume map needs to follow the code.
    resume: Option<resume::Carry>,
    /// Defined source functions rewritten so far.
    code_index: u32,
    cached_sites: u64,
}
impl Rewrite<'_> {
    /// Leaves the poll's result on the stack: 1 when it entered
    /// vm_checkpoint (page entries may have changed), else 0.
    fn stop_poll(&mut self, function: &mut enc::Function) {
        // Only source-function entries and source loop headers call this.
        // Appended address/queue helpers finish before a source safe point;
        // physical address temporaries never survive this call.
        function.instruction(&I::Call(self.poll()));
        self.stop_polls += 1;
    }
    fn source_function_index(&self, index: u32) -> u32 {
        if index < self.source.imported_functions {
            index
        } else {
            index + 1
        }
    }
    fn root(&self) -> u32 {
        self.source.globals
    }
    fn scratch(&self) -> u32 {
        self.root() + 1
    }
    fn replica(&self) -> u32 {
        self.root() + 2
    }
    /// This instance's copy of the root's page count, read with an acquire
    /// load by the outlined path and after a checkpoint. Private: not
    /// exported, and every instance (thread, fork child, exec image, side
    /// module) starts it at 0, which sends its first access to the helper.
    fn extent(&self) -> u32 {
        self.root() + 3
    }
    /// Read the root's page count with an acquire load into `extent`.
    fn refresh_extent(&self, f: &mut enc::Function, root: impl Fn(&mut enc::Function)) {
        root(f);
        f.instruction(&I::I32AtomicLoad(enc::MemArg {
            offset: 0,
            align: 2,
            memory_index: 0,
        }));
        f.instruction(&I::GlobalSet(self.extent()));
    }
    fn data_init(&self, segment: u32) -> u32 {
        self.helper.function_base + self.helper.shape.functions.len() as u32 + segment
    }
    fn init(&self) -> u32 {
        self.data_init(self.source.data)
    }
    fn side_init_type(&self) -> u32 {
        self.helper.type_base
            + self.helper.shape.types.len() as u32
            + 2
            + self.wrappers.len() as u32
    }
    fn side_init(&self) -> u32 {
        // Wrappers occupy the indices immediately after __vm_initialize.
        // The side entry stays after them so those indices do not move.
        self.init() + 1 + self.wrappers.len() as u32
    }
    fn poll_type(&self) -> u32 {
        self.side_init_type() + u32::from(self.side_module)
    }
    fn poll(&self) -> u32 {
        // The safe-point poll follows the side entry, then the outlined
        // access paths, one per wrapper.
        self.side_init() + u32::from(self.side_module)
    }
    fn outlined_access(&self, wrapper: usize) -> u32 {
        self.poll() + 1 + wrapper as u32
    }
    /// Page-cache fills follow the outlined paths, one per rights and width.
    fn fill(&self, fill: u32) -> u32 {
        self.outlined_access(self.wrappers.len()) + fill
    }
    fn wrapper_type(&self, wrapper: usize) -> u32 {
        self.helper.type_base + self.helper.shape.types.len() as u32 + 2 + wrapper as u32
    }
    fn helper_function(&self, name: &str) -> u32 {
        self.helper.function_base + self.helper.shape.exports[name].1
    }
    fn add_types(&mut self, ts: &mut enc::TypeSection) {
        for t in &self.helper.shape.types {
            ts.ty().function(
                t.params().iter().copied().map(val),
                t.results().iter().copied().map(val),
            );
        }
        ts.ty().function([V::I32], []);
        ts.ty().function([V::I32, V::I32, V::I32], []);
        for w in &self.wrappers {
            ts.ty().function(
                std::iter::once(V::I32)
                    .chain(w.access.values.iter().copied())
                    .chain(std::iter::once(V::I32))
                    .collect::<Vec<_>>(),
                w.access.result,
            );
        }
        if self.side_module {
            ts.ty().function([], []);
        }
        // The safe-point poll returns 1 when it entered vm_checkpoint.
        ts.ty().function([], [V::I32]);
        // A page-cache fill: (base, offset) -> delta << 32 | page base, or 0.
        ts.ty().function([V::I32, V::I32], [V::I64]);
        self.types_done = true;
    }
    fn add_functions(&mut self, fs: &mut enc::FunctionSection) {
        for t in self
            .helper
            .shape
            .functions
            .iter()
            .skip(self.helper.shape.imported_functions as usize)
        {
            fs.function(self.helper.type_base + t);
        }
        for _ in 0..self.source.data {
            fs.function(self.helper.type_base + self.helper.shape.types.len() as u32 + 1);
        }
        fs.function(self.helper.type_base + self.helper.shape.types.len() as u32);
        for i in 0..self.wrappers.len() {
            fs.function(self.wrapper_type(i));
        }
        if self.side_module {
            fs.function(self.side_init_type());
        }
        fs.function(self.poll_type());
        for i in 0..self.wrappers.len() {
            fs.function(self.wrapper_type(i));
        }
        for _ in 0..FILLS {
            fs.function(self.poll_type() + 1);
        }
        self.functions_done = true;
    }
    fn access_wrapper(&self, index: usize, wrapper: &AccessWrapper) -> enc::Function {
        let a = &wrapper.access;
        // Parameters: base, the operation's values, the memarg offset (an
        // i32 bit pattern of the unsigned u32). Locals: root, address, entry.
        let mut f = enc::Function::new([(3, V::I32)]);
        let offset = 1 + a.values.len() as u32;
        let (root, p, entry) = (offset + 1, offset + 2, offset + 3);
        let n = 1u32 << a.memarg.max_align;
        let page_mask = layout::PAGE_BYTES as i32 - 1;
        // Fast path: an access inside one virtual page whose page is below
        // the cached page count and whose entry grants the access's rights.
        // It makes the outlined helper's checks (bound root; offset width
        // and no wrap; extent; the entry's rights and frame; atomic
        // alignment) and yields the same physical address, without a call.
        // The extent check reads `extent`, a page count this instance read
        // earlier with an acquire load, not the root's word: an acquire load
        // at every access was about half of translated time on SpiderMonkey
        // (see the README). Every other access (a page-crossing span,
        // scratch staging, a failed check) calls the unchanged outlined
        // path, which traps where it must. Kept small: engines inline small
        // wrappers at their call sites.
        f.instruction(&I::Block(enc::BlockType::Empty));
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::LocalTee(root));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
        // p = base + offset; p < base exactly when the unsigned sum
        // exceeds u32::MAX (the helper's 64-bit width and wrap checks).
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(offset));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalTee(p));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32LtU);
        f.instruction(&I::BrIf(0));
        if a.atomic {
            // Atomic alignment, which also keeps the access in one page.
            f.instruction(&I::LocalGet(p));
            f.instruction(&I::I32Const(n as i32 - 1));
            f.instruction(&I::I32And);
            f.instruction(&I::BrIf(0));
        } else if n > 1 {
            // The n bytes stay in one page: (p mod PAGE) <= PAGE - n.
            f.instruction(&I::LocalGet(p));
            f.instruction(&I::I32Const(page_mask));
            f.instruction(&I::I32And);
            f.instruction(&I::I32Const((layout::PAGE_BYTES - n) as i32));
            f.instruction(&I::I32GtU);
            f.instruction(&I::BrIf(0));
        }
        // Within one page, p + n <= pages * PAGE exactly when the page index
        // is below the page count. The cached count is one this thread read
        // with an acquire load (or 0), so every entry below it was published
        // before this access, as with an acquire load here.
        f.instruction(&I::LocalGet(p));
        f.instruction(&I::I32Const(layout::PAGE_BYTES.trailing_zeros() as i32));
        f.instruction(&I::I32ShrU);
        f.instruction(&I::LocalTee(entry));
        f.instruction(&I::GlobalGet(self.extent()));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(0));
        // The page's entry, in the table after the root header. The slot of
        // a page below the extent lies inside the root's table.
        f.instruction(&I::LocalGet(root));
        f.instruction(&I::LocalGet(entry));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::I32Shl);
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Load(enc::MemArg {
            offset: layout::ROOT_HEADER_BYTES.into(),
            align: 2,
            memory_index: 0,
        }));
        // Refuse a missing right or a missing frame (entry < PAGE).
        f.instruction(&I::LocalTee(entry));
        f.instruction(&I::I32Const(a.rights as i32));
        f.instruction(&I::I32And);
        f.instruction(&I::I32Const(a.rights as i32));
        f.instruction(&I::I32Ne);
        f.instruction(&I::BrIf(0));
        f.instruction(&I::LocalGet(entry));
        f.instruction(&I::I32Const(layout::PAGE_BYTES as i32));
        f.instruction(&I::I32LtU);
        f.instruction(&I::BrIf(0));
        // frame | page offset; a direct address, so a store needs no commit.
        f.instruction(&I::LocalGet(entry));
        f.instruction(&I::I32Const(!page_mask));
        f.instruction(&I::I32And);
        f.instruction(&I::LocalGet(p));
        f.instruction(&I::I32Const(page_mask));
        f.instruction(&I::I32And);
        f.instruction(&I::I32Or);
        self.access_operation(&mut f, wrapper);
        f.instruction(&I::Return);
        f.instruction(&I::End);
        // Every other access: the outlined path, a separate function so
        // this one stays small.
        for local in 0..=offset {
            f.instruction(&I::LocalGet(local));
        }
        f.instruction(&I::Call(self.outlined_access(index)));
        f.instruction(&I::End);
        f
    }
    /// The checked outlined access, as before the fast path existed.
    fn outlined_access_path(&self, wrapper: &AccessWrapper) -> enc::Function {
        let a = &wrapper.access;
        let mut f = enc::Function::new([(2, V::I32)]);
        let offset = 1 + a.values.len() as u32;
        let base = offset + 1;
        // Refresh the cached page count from a bound root; the helper below
        // makes its own checks against the root's word either way.
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::If(enc::BlockType::Empty));
        self.refresh_extent(&mut f, |f| {
            f.instruction(&I::GlobalGet(self.root()));
        });
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(0));
        if a.write && !a.atomic {
            f.instruction(&I::LocalTee(base));
        }
        f.instruction(&I::LocalGet(offset));
        f.instruction(&I::I64ExtendI32U);
        f.instruction(&I::I32Const(1 << a.memarg.max_align));
        if a.atomic {
            f.instruction(&I::I32Const(a.rights as i32));
        }
        f.instruction(&I::GlobalGet(self.root()));
        if !a.atomic {
            f.instruction(&I::GlobalGet(self.scratch()));
        }
        f.instruction(&I::Call(self.helper_function(if a.atomic {
            "vm_atomic_address"
        } else if a.write {
            "vm_write_address"
        } else {
            "vm_read_address"
        })));
        if a.write && !a.atomic {
            f.instruction(&I::LocalTee(base + 1));
        }
        self.access_operation(&mut f, wrapper);
        if a.write && !a.atomic {
            // vm_write_commit returns at once unless the helper chose
            // scratch; test that here and call it only for staged stores.
            f.instruction(&I::LocalGet(base + 1));
            f.instruction(&I::GlobalGet(self.scratch()));
            f.instruction(&I::I32Eq);
            f.instruction(&I::If(enc::BlockType::Empty));
            f.instruction(&I::LocalGet(base));
            f.instruction(&I::LocalGet(offset));
            f.instruction(&I::I64ExtendI32U);
            f.instruction(&I::I32Const(1 << a.memarg.max_align));
            f.instruction(&I::GlobalGet(self.root()));
            f.instruction(&I::GlobalGet(self.scratch()));
            f.instruction(&I::LocalGet(base + 1));
            f.instruction(&I::Call(self.helper_function("vm_write_commit")));
            f.instruction(&I::End);
        }
        f.instruction(&I::End);
        f
    }
    /// With the physical address on the stack, push the operation's values
    /// and perform it (waits and notify through their queue helpers).
    fn access_operation(&self, f: &mut enc::Function, wrapper: &AccessWrapper) {
        let a = &wrapper.access;
        for i in 0..a.values.len() {
            f.instruction(&I::LocalGet(1 + i as u32));
        }
        match a.name {
            "MemoryAtomicWait32" | "MemoryAtomicWait64" => {
                f.instruction(&I::GlobalGet(self.root()));
                f.instruction(&I::GlobalGet(self.replica()));
                f.instruction(&I::Call(self.helper_function(
                    if a.name == "MemoryAtomicWait32" {
                        "vm_wait32"
                    } else {
                        "vm_wait64"
                    },
                )));
            }
            "MemoryAtomicNotify" => {
                f.instruction(&I::Call(self.helper_function("vm_notify")));
            }
            _ => {
                f.raw(wrapper.instruction.iter().copied());
            }
        }
    }
    /// A plain access through page-cache slot `slot`, with the base and the
    /// access's values on the stack. Hit: base - tag <= PAGE - width -
    /// offset (unsigned, 64-bit), i.e. [base + offset, + width) lies in the
    /// slot's page; then the original instruction runs at base + delta.
    /// Miss: fill the slot, or, when the fill refuses, take the access
    /// wrapper (which traps where it must).
    #[allow(clippy::too_many_arguments)]
    fn cached_access(
        &self,
        f: &mut enc::Function,
        a: &Access,
        cache: &Cache<impl Fn(V) -> u32>,
        slot: u32,
        offset: u32,
        wrapper: u32,
        instruction: I<'_>,
    ) {
        let width = 1u64 << a.memarg.max_align;
        let (tag, delta) = (cache.tag + slot, cache.delta + slot);
        let value = a.values.first().copied();
        let result = a
            .result
            .map_or(enc::BlockType::Empty, enc::BlockType::Result);
        if let Some(t) = value {
            f.instruction(&I::LocalSet((cache.value)(t)));
        }
        f.instruction(&I::LocalSet(cache.base));
        f.instruction(&I::Block(result));
        f.instruction(&I::LocalGet(cache.base));
        f.instruction(&I::I64ExtendI32U);
        f.instruction(&I::LocalGet(tag));
        f.instruction(&I::I64Sub);
        f.instruction(&I::I64Const(
            (u64::from(layout::PAGE_BYTES) - width - u64::from(offset)) as i64,
        ));
        f.instruction(&I::I64LeU);
        f.instruction(&I::If(enc::BlockType::Result(V::I32)));
        f.instruction(&I::LocalGet(cache.base));
        f.instruction(&I::LocalGet(delta));
        f.instruction(&I::I32Add);
        f.instruction(&I::Else);
        f.instruction(&I::LocalGet(cache.base));
        f.instruction(&I::I32Const(offset as i32));
        f.instruction(&I::Call(
            self.fill(fill_index(if a.write { 2 } else { 1 }, width)),
        ));
        f.instruction(&I::LocalTee(cache.filled));
        f.instruction(&I::I64Eqz);
        f.instruction(&I::If(enc::BlockType::Empty));
        f.instruction(&I::LocalGet(cache.base));
        if let Some(t) = value {
            f.instruction(&I::LocalGet((cache.value)(t)));
        }
        f.instruction(&I::I32Const(offset as i32));
        f.instruction(&I::Call(wrapper));
        f.instruction(&I::Br(2)); // out of the outer block, with its result
        f.instruction(&I::End);
        // tag = page (low half), delta = frame - page (high half).
        f.instruction(&I::LocalGet(cache.filled));
        f.instruction(&I::I64Const(0xffff_ffff));
        f.instruction(&I::I64And);
        f.instruction(&I::LocalSet(tag));
        f.instruction(&I::LocalGet(cache.filled));
        f.instruction(&I::I64Const(32));
        f.instruction(&I::I64ShrU);
        f.instruction(&I::I32WrapI64);
        f.instruction(&I::LocalTee(delta));
        f.instruction(&I::LocalGet(cache.base));
        f.instruction(&I::I32Add);
        f.instruction(&I::End);
        if let Some(t) = value {
            f.instruction(&I::LocalGet((cache.value)(t)));
        }
        f.instruction(&instruction);
        f.instruction(&I::End);
    }
    /// A page-cache fill for a plain access of `width` bytes needing
    /// `rights`: (base, offset) -> (frame - page) << 32 | page, where page
    /// is the virtual page base of base + offset, or 0 when the access
    /// wrapper's inline path would not take the access. It makes exactly
    /// that path's checks (bound root; no unsigned wrap; one page; page
    /// index below the extent copy; the entry's rights and a nonzero
    /// frame), so a slot only ever holds a translation the wrapper would
    /// have used. A nonzero frame makes every success nonzero.
    fn fill_function(&self, fill: u32) -> enc::Function {
        let rights = fill / 5 + 1;
        let width = 1u32 << (fill % 5);
        let page_mask = layout::PAGE_BYTES as i32 - 1;
        let mut f = enc::Function::new([(3, V::I32)]);
        let (root, p, entry) = (2, 3, 4);
        f.instruction(&I::Block(enc::BlockType::Empty));
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::LocalTee(root));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalTee(p));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32LtU);
        f.instruction(&I::BrIf(0));
        if width > 1 {
            f.instruction(&I::LocalGet(p));
            f.instruction(&I::I32Const(page_mask));
            f.instruction(&I::I32And);
            f.instruction(&I::I32Const((layout::PAGE_BYTES - width) as i32));
            f.instruction(&I::I32GtU);
            f.instruction(&I::BrIf(0));
        }
        f.instruction(&I::LocalGet(p));
        f.instruction(&I::I32Const(layout::PAGE_BYTES.trailing_zeros() as i32));
        f.instruction(&I::I32ShrU);
        f.instruction(&I::LocalTee(entry));
        f.instruction(&I::GlobalGet(self.extent()));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(0));
        f.instruction(&I::LocalGet(root));
        f.instruction(&I::LocalGet(entry));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::I32Shl);
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Load(enc::MemArg {
            offset: layout::ROOT_HEADER_BYTES.into(),
            align: 2,
            memory_index: 0,
        }));
        f.instruction(&I::LocalTee(entry));
        f.instruction(&I::I32Const(rights as i32));
        f.instruction(&I::I32And);
        f.instruction(&I::I32Const(rights as i32));
        f.instruction(&I::I32Ne);
        f.instruction(&I::BrIf(0));
        f.instruction(&I::LocalGet(entry));
        f.instruction(&I::I32Const(layout::PAGE_BYTES as i32));
        f.instruction(&I::I32LtU);
        f.instruction(&I::BrIf(0));
        // (frame - page) << 32 | page
        f.instruction(&I::LocalGet(entry));
        f.instruction(&I::I32Const(!page_mask));
        f.instruction(&I::I32And);
        f.instruction(&I::LocalGet(p));
        f.instruction(&I::I32Const(!page_mask));
        f.instruction(&I::I32And);
        f.instruction(&I::LocalTee(p));
        f.instruction(&I::I32Sub);
        f.instruction(&I::I64ExtendI32U);
        f.instruction(&I::I64Const(32));
        f.instruction(&I::I64Shl);
        f.instruction(&I::LocalGet(p));
        f.instruction(&I::I64ExtendI32U);
        f.instruction(&I::I64Or);
        f.instruction(&I::Return);
        f.instruction(&I::End);
        f.instruction(&I::I64Const(0));
        f.instruction(&I::End);
        f
    }
    /// The safe-point poll at every source function entry and loop header.
    /// It reads what vm_checkpoint reads, in the same order (the group's
    /// run word, the replica's run word, its stop request: acquire loads)
    /// and returns when the replica runs with no request pending. Anything
    /// else (an unbound root or replica, a stop, a request to acknowledge)
    /// calls vm_checkpoint, which parks or traps as before.
    fn safe_point_poll(&self) -> enc::Function {
        let mut f = enc::Function::new([(2, V::I32)]);
        let (root, replica) = (0, 1);
        let load = |f: &mut enc::Function, local: u32, at: u32| {
            f.instruction(&I::LocalGet(local));
            if at != 0 {
                f.instruction(&I::I32Const(at as i32));
                f.instruction(&I::I32Add);
            }
            f.instruction(&I::I32AtomicLoad(enc::MemArg {
                offset: 0,
                align: 2,
                memory_index: 0,
            }));
        };
        f.instruction(&I::Block(enc::BlockType::Empty));
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::LocalTee(root));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
        f.instruction(&I::GlobalGet(self.replica()));
        f.instruction(&I::LocalTee(replica));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
        load(&mut f, root, layout::ROOT_RUN);
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
        load(&mut f, replica, layout::REPLICA_RUN);
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
        load(&mut f, replica, layout::REPLICA_REQUEST);
        f.instruction(&I::BrIf(0));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::Return);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(root));
        f.instruction(&I::LocalGet(replica));
        f.instruction(&I::Call(self.helper_function("vm_checkpoint")));
        // A parked replica resumes with the extent as the pause left it.
        self.refresh_extent(&mut f, |f| {
            f.instruction(&I::LocalGet(root));
        });
        // vm_checkpoint may have acknowledged a pause, after which page
        // entries may have changed: the caller drops its cached pages.
        f.instruction(&I::I32Const(1));
        f.instruction(&I::End);
        f
    }
    fn add_globals(&mut self, gs: &mut enc::GlobalSection) {
        // Root, scratch and replica (exported), then the private extent.
        for _ in 0..4 {
            gs.global(
                enc::GlobalType {
                    val_type: V::I32,
                    mutable: true,
                    shared: false,
                },
                &enc::ConstExpr::i32_const(0),
            );
        }
        self.globals_done = true;
    }
    fn add_exports(&mut self, es: &mut enc::ExportSection) {
        es.export("__vm_root", enc::ExportKind::Global, self.root());
        es.export("__vm_scratch", enc::ExportKind::Global, self.scratch());
        es.export("__vm_replica", enc::ExportKind::Global, self.replica());
        es.export(
            "__vm_checkpoint",
            enc::ExportKind::Func,
            self.helper_function("vm_checkpoint"),
        );
        es.export(
            "__vm_worker_wait32",
            enc::ExportKind::Func,
            self.helper_function("vm_worker_wait32"),
        );
        es.export("__vm_initialize", enc::ExportKind::Func, self.init());
        es.export(
            "__vm_host_span",
            enc::ExportKind::Func,
            self.helper_function("vm_span"),
        );
        if self.side_module {
            es.export(
                "__vm_side_initialize",
                enc::ExportKind::Func,
                self.side_init(),
            );
        }
        if self.resume.is_some() {
            // Generated resume code copies translated bodies, which read
            // these globals; it imports a program's globals by these names.
            for global in self.root()..=self.extent() {
                es.export(
                    &format!("{}{global}", abi::WPK_FORK_RESUME_GLOBAL_EXPORT_PREFIX),
                    enc::ExportKind::Global,
                    global,
                );
            }
        }
        self.exports_done = true;
    }
    fn initialize(&self) -> enc::Function {
        let mut f = enc::Function::new([(3, V::I32)]); // fresh=0, offset=1, chunk=2, initialize=3
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::GlobalGet(self.replica()));
        f.instruction(&I::Call(self.helper_function("vm_initialize_gate")));
        f.instruction(&I::LocalTee(3));
        f.instruction(&I::If(enc::BlockType::Empty));
        for &(segment, base, length) in &self.source.active {
            f.instruction(&I::I32Const(base as i32));
            f.instruction(&I::I32Const(length as i32));
            f.instruction(&I::I32Const(2));
            f.instruction(&I::GlobalGet(self.root()));
            f.instruction(&I::Call(self.helper_function("vm_span")));
            f.instruction(&I::Drop);
            f.instruction(&I::I32Const(0));
            f.instruction(&I::LocalSet(1));
            f.instruction(&I::Block(enc::BlockType::Empty));
            f.instruction(&I::Loop(enc::BlockType::Empty));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::I32Const(length as i32));
            f.instruction(&I::I32GeU);
            f.instruction(&I::BrIf(1));
            f.instruction(&I::GlobalGet(self.root()));
            f.instruction(&I::GlobalGet(self.replica()));
            f.instruction(&I::Call(self.helper_function("vm_bulk_poll")));
            f.instruction(&I::I32Const(65536));
            f.instruction(&I::I32Const(base as i32));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::I32Add);
            f.instruction(&I::I32Const(65535));
            f.instruction(&I::I32And);
            f.instruction(&I::I32Sub);
            f.instruction(&I::LocalSet(2));
            f.instruction(&I::LocalGet(2));
            f.instruction(&I::I32Const(length as i32));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::I32Sub);
            f.instruction(&I::I32GtU);
            f.instruction(&I::If(enc::BlockType::Empty));
            f.instruction(&I::I32Const(length as i32));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::I32Sub);
            f.instruction(&I::LocalSet(2));
            f.instruction(&I::End);
            f.instruction(&I::I32Const(base as i32));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::I32Add);
            f.instruction(&I::LocalGet(2));
            f.instruction(&I::I32Const(2));
            f.instruction(&I::GlobalGet(self.root()));
            f.instruction(&I::Call(self.helper_function("vm_span")));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::LocalGet(2));
            f.instruction(&I::MemoryInit {
                mem: 0,
                data_index: segment,
            });
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::LocalGet(2));
            f.instruction(&I::I32Add);
            f.instruction(&I::LocalSet(1));
            f.instruction(&I::Br(0));
            f.instruction(&I::End);
            f.instruction(&I::End);
        }
        f.instruction(&I::End);
        // Native instantiation drops active segments before running start.
        // Attached replicas also drop them, without replaying data or start.
        for &(segment, _, _) in &self.source.active {
            f.instruction(&I::DataDrop(segment));
        }
        if let Some(start) = self.source.start {
            f.instruction(&I::LocalGet(3));
            f.instruction(&I::If(enc::BlockType::Empty));
            f.instruction(&I::Call(self.source_function_index(start)));
            f.instruction(&I::End);
        }
        f.instruction(&I::End);
        f
    }
    fn side_initialize(&self) -> enc::Function {
        // The process-init gate cannot start a library in an already
        // initialized address space: fresh initialization traps, and attach
        // skips the original start. This entry calls that start after the
        // loader has published the parent root, scratch, and replica.
        let mut f = enc::Function::new([]);
        if let Some(start) = self.source.start {
            f.instruction(&I::Call(self.source_function_index(start)));
        }
        f.instruction(&I::End);
        f
    }
    fn data_initializer(&self, segment: u32) -> enc::Function {
        // All destination permissions and the whole immutable source must be
        // valid before a chunk writes. A native zero-length probe at the end
        // checks data.drop state without staging the complete source.
        let mut f = enc::Function::new([(2, V::I32), (1, V::I64)]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::Call(self.helper_function("vm_span")));
        f.instruction(&I::Drop);
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I64ExtendI32U);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I64ExtendI32U);
        f.instruction(&I::I64Add);
        f.instruction(&I::LocalTee(5));
        f.instruction(&I::I64Const(
            self.source.data_lengths[segment as usize] as i64,
        ));
        f.instruction(&I::I64GtU);
        f.instruction(&I::If(enc::BlockType::Empty));
        f.instruction(&I::Unreachable);
        f.instruction(&I::End);
        f.instruction(&I::GlobalGet(self.scratch()));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32WrapI64);
        f.instruction(&I::I32Const(0));
        f.instruction(&I::MemoryInit {
            mem: 0,
            data_index: segment,
        });
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::Block(enc::BlockType::Empty));
        f.instruction(&I::Loop(enc::BlockType::Empty));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(1));
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::GlobalGet(self.replica()));
        f.instruction(&I::Call(self.helper_function("vm_bulk_poll")));
        f.instruction(&I::I32Const(65536));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Const(65535));
        f.instruction(&I::I32And);
        f.instruction(&I::I32Sub);
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Sub);
        f.instruction(&I::I32GtU);
        f.instruction(&I::If(enc::BlockType::Empty));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Sub);
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::GlobalGet(self.root()));
        f.instruction(&I::Call(self.helper_function("vm_span")));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::MemoryInit {
            mem: 0,
            data_index: segment,
        });
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::Br(0));
        f.instruction(&I::End);
        f.instruction(&I::End);
        f.instruction(&I::End);
        f
    }
}
impl Reencode for Rewrite<'_> {
    type Error = anyhow::Error;
    fn function_index(&mut self, index: u32) -> R<u32> {
        Ok(self.source_function_index(index))
    }
    fn parse_import_section(
        &mut self,
        section: &mut enc::ImportSection,
        reader: p::ImportSectionReader<'_>,
    ) -> R<()> {
        reencode::utils::parse_import_section(self, section, reader)?;
        section.import(
            growth::MODULE,
            growth::IMPORT,
            enc::EntityType::Function(self.helper.type_base + self.helper.shape.functions[0]),
        );
        Ok(())
    }
    fn memory_type(&mut self, _: p::MemoryType) -> R<enc::MemoryType> {
        Ok(enc::MemoryType {
            minimum: 1,
            maximum: Some(65536),
            memory64: false,
            shared: true,
            page_size_log2: None,
        })
    }
    fn parse_type_section(
        &mut self,
        ts: &mut enc::TypeSection,
        reader: p::TypeSectionReader<'_>,
    ) -> R<()> {
        reencode::utils::parse_type_section(self, ts, reader)?;
        self.add_types(ts);
        Ok(())
    }
    fn parse_function_section(
        &mut self,
        fs: &mut enc::FunctionSection,
        reader: p::FunctionSectionReader<'_>,
    ) -> R<()> {
        reencode::utils::parse_function_section(self, fs, reader)?;
        self.add_functions(fs);
        Ok(())
    }
    fn parse_global_section(
        &mut self,
        gs: &mut enc::GlobalSection,
        reader: p::GlobalSectionReader<'_>,
    ) -> R<()> {
        reencode::utils::parse_global_section(self, gs, reader)?;
        self.add_globals(gs);
        Ok(())
    }
    fn parse_export_section(
        &mut self,
        es: &mut enc::ExportSection,
        reader: p::ExportSectionReader<'_>,
    ) -> R<()> {
        reencode::utils::parse_export_section(self, es, reader)?;
        self.add_exports(es);
        Ok(())
    }
    fn parse_data(&mut self, ds: &mut enc::DataSection, d: p::Data<'_>) -> R<()> {
        ds.passive(d.data.iter().copied());
        Ok(())
    }
    fn data_count(&mut self, _: u32) -> R<u32> {
        self.data_count_done = true;
        Ok(self.source.data)
    }
    fn intersperse_section_hook(
        &mut self,
        module: &mut enc::Module,
        _: Option<enc::SectionId>,
        before: Option<enc::SectionId>,
    ) -> R<()> {
        // Binary section IDs are not their order: tags precede globals and
        // data-count precedes code. Use the specification's section order.
        let next = before
            .map(|s| match s {
                enc::SectionId::Tag => 6,
                enc::SectionId::Global => 7,
                enc::SectionId::Export => 8,
                enc::SectionId::Start => 9,
                enc::SectionId::Element => 10,
                enc::SectionId::DataCount => 11,
                enc::SectionId::Code => 12,
                enc::SectionId::Data => 13,
                other => other as u8,
            })
            .unwrap_or(255);
        if !self.types_done && next > 1 {
            let mut ts = enc::TypeSection::new();
            self.add_types(&mut ts);
            module.section(&ts);
        }
        if !self.functions_done && next > 3 {
            let mut fs = enc::FunctionSection::new();
            self.add_functions(&mut fs);
            module.section(&fs);
        }
        if !self.globals_done && next > 7 {
            let mut gs = enc::GlobalSection::new();
            self.add_globals(&mut gs);
            module.section(&gs);
        }
        if !self.exports_done && next > 8 {
            let mut es = enc::ExportSection::new();
            self.add_exports(&mut es);
            module.section(&es);
        }
        if !self.data_count_done && (before == Some(enc::SectionId::Code) || before.is_none()) {
            module.section(&enc::DataCountSection {
                count: self.source.data,
            });
            self.data_count_done = true;
        }
        Ok(())
    }
    fn parse_code_section(
        &mut self,
        cs: &mut enc::CodeSection,
        reader: p::CodeSectionReader<'_>,
    ) -> R<()> {
        reencode::utils::parse_code_section(self, cs, reader)?;
        for payload in Parser::new(0).parse_all(self.helper.bytes) {
            if let Payload::CodeSectionEntry(body) = payload? {
                self.helper.parse_function_body(cs, body)?;
            }
        }
        for segment in 0..self.source.data {
            cs.function(&self.data_initializer(segment));
        }
        cs.function(&self.initialize());
        for (index, wrapper) in self.wrappers.iter().enumerate() {
            cs.function(&self.access_wrapper(index, wrapper));
        }
        if self.side_module {
            cs.function(&self.side_initialize());
        }
        cs.function(&self.safe_point_poll());
        for wrapper in &self.wrappers {
            cs.function(&self.outlined_access_path(wrapper));
        }
        for fill in 0..FILLS {
            cs.function(&self.fill_function(fill));
        }
        Ok(())
    }
    fn parse_function_body(
        &mut self,
        cs: &mut enc::CodeSection,
        body: p::FunctionBody<'_>,
    ) -> R<()> {
        let locals = body
            .get_locals_reader()?
            .into_iter()
            .map(|r| r.map(|(n, t)| (n, val(t))))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let plan = page_cache::plan(&body).map_err(E::UserError)?;
        let function = self.source.imported_functions + self.code_index;
        self.code_index += 1;
        let params = self.source.types[self.source.functions[function as usize] as usize]
            .params()
            .len() as u32;
        // Page-cache locals after the source's: one temporary per value type
        // an access may carry, the base, the fill result, then tags and deltas.
        let first = params + locals.iter().map(|(n, _)| *n).sum::<u32>();
        let cache = Cache {
            value: |t: V| {
                first
                    + match t {
                        V::I32 => 0,
                        V::I64 => 1,
                        V::F32 => 2,
                        V::F64 => 3,
                        _ => 4,
                    }
            },
            base: first + 5,
            filled: first + 6,
            tag: first + 7,
            delta: first + 7 + plan.slots,
        };
        let mut locals = locals;
        if plan.slots > 0 {
            locals.extend([
                (1, V::I32),
                (1, V::I64),
                (1, V::F32),
                (1, V::F64),
                (1, V::V128),
            ]);
            locals.extend([
                (1, V::I32),
                (1, V::I64),
                (plan.slots, V::I64),
                (plan.slots, V::I32),
            ]);
        }
        let empty = |f: &mut enc::Function| {
            for slot in 0..plan.slots {
                f.instruction(&I::I64Const(CACHE_EMPTY));
                f.instruction(&I::LocalSet(cache.tag + slot));
            }
        };
        let mut f = enc::Function::new(locals);
        self.stop_poll(&mut f);
        f.instruction(&I::Drop);
        let base = body.range().start;
        let mut boundaries = Vec::new();
        // Whether each open block lies in a cache region.
        let mut region = vec![false];
        let mut ordinal = 0u32;
        let mut site = 0usize;
        let mut ops = body.get_operators_reader()?;
        while !ops.eof() {
            if self.resume.is_some() {
                boundaries.push(((ops.original_position() - base) as u32, f.byte_len() as u32));
            }
            let op = ops.read()?;
            if matches!(
                op,
                O::Block { .. }
                    | O::If { .. }
                    | O::Loop { .. }
                    | O::Try { .. }
                    | O::TryTable { .. }
            ) {
                let head = plan.heads.contains(&ordinal);
                ordinal += 1;
                if head {
                    // The only way into a region from outside it.
                    empty(&mut f);
                }
                region.push(head || region.last() == Some(&true));
            } else if matches!(op, O::End | O::Delegate { .. }) && region.len() > 1 {
                region.pop();
            }
            if matches!(op, O::Loop { .. }) {
                f.instruction(&self.instruction(op)?);
                self.stop_poll(&mut f);
                if region.last() == Some(&true) {
                    // A checkpoint may have let page entries change.
                    f.instruction(&I::If(enc::BlockType::Empty));
                    empty(&mut f);
                    f.instruction(&I::End);
                } else {
                    f.instruction(&I::Drop);
                }
                continue;
            }
            if let Some(a) = access(&op) {
                let a = a.map_err(E::UserError)?;
                *self.counts.entry(a.name.into()).or_default() += 1;
                let key = operation_key(op.clone()).map_err(E::UserError)?;
                // A memory32 memarg offset fits in 32 bits (validated). Pass
                // its bit pattern; the wrapper adds it unsigned and the
                // outlined path zero-extends it for the 64-bit helper sum.
                let memarg_offset = u32::try_from(a.memarg.offset)
                    .map_err(|_| error("memory32 offset wider than 32 bits"))?;
                let wrapper = self.init() + 1 + self.wrapper_indices[&key];
                let slot = if a.atomic {
                    None
                } else {
                    site += 1;
                    plan.sites[site - 1]
                };
                match slot {
                    Some(slot) => {
                        self.cached_sites += 1;
                        let instruction = self.instruction(op)?;
                        self.cached_access(
                            &mut f,
                            &a,
                            &cache,
                            slot,
                            memarg_offset,
                            wrapper,
                            instruction,
                        );
                    }
                    None => {
                        f.instruction(&I::I32Const(memarg_offset as i32));
                        f.instruction(&I::Call(wrapper));
                    }
                }
                continue;
            }
            match op {
                O::MemoryCopy {
                    dst_mem: 0,
                    src_mem: 0,
                } => {
                    f.instruction(&I::GlobalGet(self.root()));
                    f.instruction(&I::GlobalGet(self.scratch()));
                    f.instruction(&I::GlobalGet(self.replica()));
                    f.instruction(&I::Call(self.helper_function("vm_copy")));
                    *self.counts.entry("MemoryCopy".into()).or_default() += 1;
                }
                O::MemoryFill { mem: 0 } => {
                    f.instruction(&I::GlobalGet(self.root()));
                    f.instruction(&I::Call(self.helper_function("vm_fill")));
                    *self.counts.entry("MemoryFill".into()).or_default() += 1;
                }
                O::MemorySize { mem: 0 } | O::MemoryGrow { mem: 0 } => {
                    let grow = matches!(op, O::MemoryGrow { .. });
                    f.instruction(&I::GlobalGet(self.root()));
                    f.instruction(&I::Call(self.helper_function(if grow {
                        "vm_grow"
                    } else {
                        "vm_size"
                    })));
                    *self
                        .counts
                        .entry(if grow { "MemoryGrow" } else { "MemorySize" }.into())
                        .or_default() += 1;
                }
                O::MemoryInit { mem: 0, data_index } => {
                    f.instruction(&I::Call(self.data_init(data_index)));
                    *self.counts.entry("MemoryInit".into()).or_default() += 1;
                }
                O::MemoryDiscard { .. } => return Err(error("memory.discard is not yet admitted")),
                _ => {
                    f.instruction(&self.instruction(op)?);
                }
            }
        }
        if let Some(carry) = &mut self.resume {
            boundaries.push(((ops.original_position() - base) as u32, f.byte_len() as u32));
            carry.boundaries.push(boundaries);
        }
        cs.function(&f);
        Ok(())
    }
}
fn check_compiled_helper_layout(bytes: &[u8], shape: &Shape) -> Result<()> {
    let bodies = Parser::new(0)
        .parse_all(bytes)
        .filter_map(|payload| match payload {
            Ok(Payload::CodeSectionEntry(body)) => Some(Ok(body)),
            Err(error) => Some(Err(error)),
            _ => None,
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // Imported SDK requests have no body. Validate marker definitions without executing
    // arbitrary code or constructing a shared memory in the build process.
    for (name, expected) in layout::WIRE {
        let export = format!("vm_layout_{name}");
        let Some(&(p::ExternalKind::Func, index)) = shape.exports.get(&export) else {
            bail!("compiled helper layout is missing marker {name}; rebuild helpers");
        };
        let function_type = &shape.types[shape.functions[index as usize] as usize];
        ensure!(
            function_type.params().is_empty() && function_type.results() == [p::ValType::I32],
            "compiled helper layout marker {name} has an invalid signature; rebuild helpers"
        );
        let body_index = index
            .checked_sub(shape.imported_functions)
            .context("layout marker cannot be an import")?;
        let body = &bodies[body_index as usize];
        ensure!(
            body.get_locals_reader()?.get_count() == 0,
            "compiled helper layout marker {name} has locals; rebuild helpers"
        );
        let mut operators = body.get_operators_reader()?;
        ensure!(
            matches!(operators.read()?, O::I32Const { value } if value as u32 == *expected)
                && matches!(operators.read()?, O::End)
                && operators.eof(),
            "compiled helper layout marker {name} differs from the translator declaration; rebuild helpers"
        );
    }
    Ok(())
}

/// Translate one already stamped, fork-prepared SDK executable. Ordinary
/// hosts refuse the required versioned import before attempting to execute it.
pub fn translate(
    source: &[u8],
    helpers: &[u8],
    digest: &str,
) -> Result<(Vec<u8>, serde_json::Value)> {
    translate_kind(source, helpers, digest, false)
}

/// Translate one stamped side module into the calling process's grouped
/// address space. The output keeps the dylink section and exports
/// `__vm_side_initialize`, which runs the original start without the
/// process-init gate.
pub fn translate_side_module(
    source: &[u8],
    helpers: &[u8],
    digest: &str,
) -> Result<(Vec<u8>, serde_json::Value)> {
    translate_kind(source, helpers, digest, true)
}

fn translate_kind(
    source: &[u8],
    helpers: &[u8],
    digest: &str,
    side_module: bool,
) -> Result<(Vec<u8>, serde_json::Value)> {
    check_sdk_input_kind(source, digest, side_module)?;
    p::Validator::new_with_features(p::WasmFeatures::all()).validate_all(helpers)?;
    let shape = scan(source)?;
    let helper_shape = scan(helpers)?;
    ensure!(
        helper_shape.imported_functions == 1
            && helper_shape.function_imports.as_slice()
                == [(growth::MODULE.to_owned(), growth::IMPORT.to_owned())]
            && helper_shape.data == 0
            && helper_shape.globals == 0
            && helper_shape.start.is_none(),
        "helpers must request only the exact versioned kernel growth import and have no static data, globals or startup"
    );
    let growth_signature = &helper_shape.types[helper_shape.functions[0] as usize];
    ensure!(
        growth_signature.params() == [p::ValType::I32]
            && growth_signature.results() == [p::ValType::I32],
        "kernel growth helper import signature is incompatible"
    );
    ensure!(
        helper_shape.exports.keys().all(|name| name == "memory"
            || REQUIRED_HELPERS.iter().any(|(helper, _, _)| name == helper)
            || layout::WIRE
                .iter()
                .any(|(key, _)| name == &format!("vm_layout_{key}"))),
        "unexpected helper export"
    );
    for (name, params, results) in REQUIRED_HELPERS {
        let Some(&(p::ExternalKind::Func, index)) = helper_shape.exports.get(*name) else {
            bail!("missing helper {name}; rebuild helpers");
        };
        let signature = &helper_shape.types[helper_shape.functions[index as usize] as usize];
        ensure!(
            signature.params() == *params && signature.results() == *results,
            "helper signature {name} differs from the translator declaration; rebuild helpers"
        );
    }
    check_compiled_helper_layout(helpers, &helper_shape)?;
    let initial = shape.initial;
    let maximum = shape.maximum;
    let (wrappers, wrapper_indices) = collect_wrappers(source)?;
    let resume_map = resume::source_map(source, &shape.exports)?;
    let mut stripped = enc::Module::new();
    for payload in Parser::new(0).parse_all(source) {
        let payload = payload?;
        if matches!(payload, Payload::StartSection { .. }) {
            continue;
        }
        if let Payload::CustomSection(ref s) = payload {
            if s.name().starts_with(".debug_")
                || s.name().starts_with("kandelo.calltypes")
                || s.name() == "kandelo.debug.lines"
                || s.name() == "kandelo.build.key"
                // Written again for the output below.
                || s.name() == abi::WPK_FORK_RESUME_MAP_SECTION
            {
                continue;
            }
        }
        if let Some((id, range)) = payload.as_section() {
            stripped.section(&enc::RawSection {
                id,
                data: &source[range],
            });
        }
    }
    let helper = Helper {
        bytes: helpers,
        type_base: shape.types.len() as u32,
        function_base: shape.functions.len() as u32,
        growth_index: shape.imported_functions,
        shape: helper_shape,
    };
    let mut rewrite = Rewrite {
        source: shape,
        helper,
        types_done: false,
        functions_done: false,
        globals_done: false,
        exports_done: false,
        data_count_done: false,
        counts: BTreeMap::new(),
        wrappers,
        wrapper_indices,
        stop_polls: 0,
        side_module,
        resume: resume_map.map(|_| resume::Carry::default()),
        code_index: 0,
        cached_sites: 0,
    };
    let mut module = enc::Module::new();
    rewrite
        .parse_core_module(&mut module, Parser::new(0), &stripped.finish())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let report = serde_json::json!({"version":layout::VERSION,"layout":layout::LAYOUT,"threadAttach":2,"cooperativeStop":3,"executionBarrier":1,"orderedWaitQueue":2,"kernelGrowth":growth::VERSION,
        "initialPages":initial,"maximumPages":maximum,"accessProfile":"outlined","accessWrappers":rewrite.wrappers.len(),
        "rewritten":rewrite.counts,"stopPolls":rewrite.stop_polls,"pageCacheSites":rewrite.cached_sites,
        "sourceSha256":format!("{:x}",Sha256::digest(source)),"helpersSha256":format!("{:x}",Sha256::digest(helpers))});
    module.section(&enc::CustomSection {
        name: Cow::Borrowed(ARTIFACT_SECTION),
        data: Cow::Owned(serde_json::to_vec(&report)?),
    });
    let mut output = require_extension(&module.finish())?;
    if let (Some(map), Some(carry)) = (resume_map, &rewrite.resume) {
        let imported = rewrite.source.imported_functions;
        output = resume::attach(&output, map, imported, carry, |index| {
            rewrite.source_function_index(index)
        })
        .context("carrying the fork resume map")?;
        resume::check_landings(source, &output, imported, carry)
            .context("checking the translated on-demand program")?;
    }
    p::Validator::new_with_features(p::WasmFeatures::all())
        .validate_all(&output)
        .context("validating grouped output")?;
    let facts = wasm_artifact::read_artifact_facts(&output).map_err(anyhow::Error::msg)?;
    let policy = wasm_artifact::grouped_memory::describe_failures(
        &output,
        &facts,
        &wasm_artifact::ArtifactPolicy::default(),
    );
    ensure!(
        policy.is_acceptable(),
        "invalid grouped executable contract: {}",
        policy.failures.join("; ")
    );
    Ok((output, report))
}
use p::ValType::{I32, I64};
// Check the private compiler/helper coupling even when the source does not
// exercise a helper. Final Wasm validation cannot detect every unused mismatch.
const REQUIRED_HELPERS: &[(&str, &[p::ValType], &[p::ValType])] = &[
    ("vm_checkpoint", &[I32, I32], &[]),
    ("vm_span", &[I32, I32, I32, I32], &[I32]),
    ("vm_read_address", &[I32, I64, I32, I32, I32], &[I32]),
    ("vm_write_address", &[I32, I64, I32, I32, I32], &[I32]),
    ("vm_write_commit", &[I32, I64, I32, I32, I32, I32], &[]),
    ("vm_bulk_poll", &[I32, I32], &[]),
    ("vm_atomic_address", &[I32, I64, I32, I32, I32], &[I32]),
    ("vm_copy", &[I32, I32, I32, I32, I32, I32], &[]),
    ("vm_fill", &[I32, I32, I32, I32], &[]),
    ("vm_size", &[I32], &[I32]),
    ("vm_initialize_gate", &[I32, I32, I32], &[I32]),
    ("vm_grow", &[I32, I32], &[I32]),
    ("vm_wait32", &[I32, I32, I64, I32, I32], &[I32]),
    ("vm_wait64", &[I32, I64, I64, I32, I32], &[I32]),
    ("vm_worker_wait32", &[I32, I32, I64, I32, I32], &[I32]),
    ("vm_notify", &[I32, I32], &[I32]),
];

// Give the existing memory import a required, versioned namespace. No index
// changes in this final pass; source references were remapped before it.
struct RequiredExtension;
impl Reencode for RequiredExtension {
    type Error = anyhow::Error;
    fn parse_import_section(
        &mut self,
        section: &mut enc::ImportSection,
        reader: p::ImportSectionReader<'_>,
    ) -> R<()> {
        for import in reader.into_imports() {
            let import = import?;
            let memory = matches!(import.ty, p::TypeRef::Memory(_));
            section.import(
                if memory {
                    EXTENSION_MODULE
                } else {
                    import.module
                },
                if memory {
                    EXTENSION_IMPORT
                } else {
                    import.name
                },
                self.entity_type(import.ty)?,
            );
        }
        Ok(())
    }
}
fn require_extension(source: &[u8]) -> Result<Vec<u8>> {
    let mut module = enc::Module::new();
    RequiredExtension
        .parse_core_module(&mut module, Parser::new(0), source)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(module.finish())
}
