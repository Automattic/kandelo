//! A side module's part in the program's guest-local continuations.
//!
//! A side module that forks is instrumented anyway, so its functions already
//! save frames. A continuation that suspends below them needs those frames in
//! the continuation's own storage, which belongs to the provider in the main
//! program. So on-demand side modules import that storage
//! (`kandelo.continuation-library.v1`) next to the host's fork storage, and
//! the program's capture kind, one global shared by every module of the
//! process, selects between them. The reference codecs go the same way.
//!
//! The program's own exports of those entities, when it can load side
//! modules, are declared here too.
use super::combined::{self, ForkTransport, REFERENCE_TYPES};
use super::*;
use anyhow::{Context, Result};
use wasm_encoder::{EntityType, ExportKind, Function, GlobalType, Instruction, RefType, TableType, ValType};
use wasm_posix_program_abi::program_extensions::continuation_library_v1 as v1;

/// reserve, commit, vector_{begin,append,finish,get}
const TRANSPORT: u32 = 0;
/// encode/decode for funcref, externref, exnref, anyref
const CODECS: u32 = 6;
pub(super) const HELPERS: u32 = 14;

/// The storage functions behind the helpers, in helper order.
const STORAGE: [&str; CODECS as usize] = [
    v1::RESERVE,
    v1::COMMIT,
    v1::VECTOR_BEGIN,
    v1::VECTOR_APPEND,
    v1::VECTOR_FINISH,
    v1::VECTOR_GET,
];

/// The imports resumed code and generated activations use.
#[derive(Clone, Copy, Debug)]
pub struct LibraryIndices {
    pub kind_global: u32,
    pub record_global: u32,
    pub cursor_global: u32,
    pub sites: u32,
    pub restored: u32,
    pub leave: u32,
}

/// `v1`'s imports by ordinal, before the module's imports are frozen.
pub(super) struct LibraryImports {
    activation: u32,
    kind: u32,
    record: u32,
    cursor: u32,
    sites: u32,
    storage: [u32; CODECS as usize],
    codecs: [u32; 8],
    restored: u32,
    leave: u32,
}

pub(super) struct LibraryRuntime {
    pub indices: LibraryIndices,
    activation: u32,
    storage: [u32; CODECS as usize],
    codecs: [u32; 8],
    pub fork: ForkTransport,
}

fn value_type(code: u8) -> ValType {
    if code == wasm_posix_program_abi::program_extensions::fork_resume_v1::I32 {
        return ValType::I32;
    }
    let index = v1::CODECS
        .iter()
        .position(|(encode, _)| v1::function(encode).is_some_and(|(params, _)| params == [code]))
        .expect("a reference codec's type");
    ValType::Ref(REFERENCE_TYPES[index])
}

impl LibraryImports {
    pub fn plan(
        add_type: &mut dyn FnMut(&[ValType], &[ValType]) -> Result<u32>,
        add_import: &mut dyn FnMut(&str, &str, EntityType) -> Result<u32>,
    ) -> Result<Self> {
        let mut global = |name, mutable| {
            let ty = GlobalType { val_type: ValType::I32, mutable, shared: false };
            add_import(v1::MODULE, name, EntityType::Global(ty))
        };
        let [activation, kind, record, cursor] =
            [v1::ACTIVATION, v1::KIND, v1::RECORD, v1::CURSOR].map(|name| {
                let (_, mutable) = v1::GLOBALS
                    .iter()
                    .find(|(global, _)| *global == name)
                    .expect("a declared global");
                global(name, *mutable)
            });
        let sites = add_import(
            v1::MODULE,
            v1::SITES_TABLE,
            EntityType::Table(TableType {
                element_type: RefType::FUNCREF,
                minimum: 1,
                maximum: None,
                table64: false,
                shared: false,
            }),
        )?;
        let mut function = |name: &str| {
            let (params, results) = v1::function(name).expect("a declared function");
            let types = |codes: &[u8]| codes.iter().copied().map(value_type).collect::<Vec<_>>();
            let ty = add_type(&types(params), &types(results))?;
            add_import(v1::MODULE, name, EntityType::Function(ty))
        };
        let mut storage = [0; CODECS as usize];
        for (import, name) in storage.iter_mut().zip(STORAGE) {
            *import = function(name)?;
        }
        let mut codecs = [0; 8];
        for (pair, (encode, decode)) in codecs.chunks_exact_mut(2).zip(v1::CODECS) {
            pair[0] = function(encode)?;
            pair[1] = function(decode)?;
        }
        Ok(Self {
            activation: activation?,
            kind: kind?,
            record: record?,
            cursor: cursor?,
            sites,
            storage,
            codecs,
            restored: function(v1::RESTORED)?,
            leave: function(v1::LEAVE)?,
        })
    }

    pub fn freeze(&self, imports: &FrozenImports, fork: ForkTransport) -> Result<LibraryRuntime> {
        let index = |ordinal| {
            imports.index(ordinal).context("unfrozen continuation library import")
        };
        let mut storage = [0; CODECS as usize];
        for (index_slot, &ordinal) in storage.iter_mut().zip(&self.storage) {
            *index_slot = index(ordinal)?;
        }
        let mut codecs = [0; 8];
        for (index_slot, &ordinal) in codecs.iter_mut().zip(&self.codecs) {
            *index_slot = index(ordinal)?;
        }
        Ok(LibraryRuntime {
            indices: LibraryIndices {
                kind_global: index(self.kind)?,
                record_global: index(self.record)?,
                cursor_global: index(self.cursor)?,
                sites: index(self.sites)?,
                restored: index(self.restored)?,
                leave: index(self.leave)?,
            },
            activation: index(self.activation)?,
            storage,
            codecs,
            fork,
        })
    }
}

/// The helpers' types, in helper order.
pub(super) fn plan_types(
    add_type: &mut dyn FnMut(&[ValType], &[ValType]) -> Result<u32>,
) -> Result<Vec<u32>> {
    use ValType::I32;
    let mut functions = vec![
        add_type(&[I32], &[I32])?,
        add_type(&[I32], &[])?,
        add_type(&[I32], &[I32])?,
        add_type(&[I32, I32], &[])?,
        add_type(&[I32], &[I32])?,
        add_type(&[I32, I32], &[I32])?,
    ];
    for ty in REFERENCE_TYPES {
        functions.push(add_type(&[ValType::Ref(ty)], &[I32])?);
        functions.push(add_type(&[I32], &[ValType::Ref(ty)])?);
    }
    debug_assert_eq!(functions.len() as u32, HELPERS);
    Ok(functions)
}

impl LibraryRuntime {
    /// Route `indices`, planned for a fork, through the helpers at `first`.
    pub fn route(&self, indices: &mut NativeRuntimeIndices, first: u32) {
        let h = |ordinal: u32| first + ordinal;
        indices.frame_reserve = h(TRANSPORT);
        indices.frame_commit = h(TRANSPORT + 1);
        indices.reference_vector_begin = h(TRANSPORT + 2);
        indices.reference_vector_append = h(TRANSPORT + 3);
        indices.reference_vector_finish = h(TRANSPORT + 4);
        indices.reference_vector_get = h(TRANSPORT + 5);
        let pair = |class: u32| CodecPair {
            encode: h(CODECS + 2 * class),
            decode: h(CODECS + 2 * class + 1),
        };
        indices.codecs = NativeReferenceCodecs {
            funcref: pair(0),
            externref: pair(1),
            exnref: pair(2),
            anyref: pair(3),
        };
        indices.library = Some(self.indices);
    }

    /// Call the program's function in a continuation's capture or resume, and
    /// the host's in a fork's.
    ///
    /// WHY this module's state global is left alone, unlike in the program's
    /// helpers: only a fork capture sets it.
    pub fn emit(&self, ordinal: u32) -> Function {
        use Instruction::*;
        let (params, result, local, fork) = if ordinal < CODECS {
            // Fork frames also name the readers of replay output.
            const FORK: [usize; CODECS as usize] = [0, 1, 5, 6, 7, 8];
            let i = (ordinal - TRANSPORT) as usize;
            let (params, results) = v1::function(STORAGE[i]).expect("a declared function");
            (
                // The program's `reserve` also takes this module's ID.
                params.len() as u32 - u32::from(i == 0),
                (!results.is_empty()).then_some(ValType::I32),
                self.storage[i],
                self.fork.frames[FORK[i]].expect("every program plans this import"),
            )
        } else {
            let i = (ordinal - CODECS) as usize;
            let result = if i % 2 == 0 {
                ValType::I32
            } else {
                ValType::Ref(REFERENCE_TYPES[i / 2])
            };
            (1, Some(result), self.codecs[i], self.fork.codecs[i])
        };
        let mut f = Function::new([]);
        f.instruction(&GlobalGet(self.indices.kind_global));
        f.instruction(&If(result.map_or(
            wasm_encoder::BlockType::Empty,
            wasm_encoder::BlockType::Result,
        )));
        if ordinal == TRANSPORT {
            f.instruction(&GlobalGet(self.activation));
        }
        for i in 0..params {
            f.instruction(&LocalGet(i));
        }
        f.instruction(&Call(local));
        f.instruction(&Else);
        for i in 0..params {
            f.instruction(&LocalGet(i));
        }
        f.instruction(&Call(fork));
        f.instruction(&End);
        f.instruction(&End);
        f
    }
}

/// What the main program exports for its side modules' imports. `indices`
/// already routes through the program's own helpers, and `reserve` is the
/// helper that takes the module's ID.
///
/// A program that resumes by replay cannot continue a side module's function.
/// It exports the capture kind alone, which tells the host that it has
/// continuations, so the host can refuse a side module they would skip.
pub(super) fn export(
    declarations: &mut ModuleDeclarationBuilder<'_, '_>,
    indices: &NativeRuntimeIndices,
    reserve: u32,
) -> Result<()> {
    let combined = indices.combined.context("the program has no continuations")?;
    const { assert!(combined::KIND_FORK == 0) };
    declarations.export(v1::KIND, ExportKind::Global, combined.kind_global)?;
    let Some(on_demand) = combined.on_demand else {
        return Ok(());
    };
    declarations.export(v1::RECORD, ExportKind::Global, indices.buf_global)?;
    declarations.export(v1::CURSOR, ExportKind::Global, on_demand.cursor_global)?;
    let mut function = |name, index| declarations.export(name, ExportKind::Func, index);
    for (name, index) in STORAGE.into_iter().zip([
        reserve,
        indices.frame_commit,
        indices.reference_vector_begin,
        indices.reference_vector_append,
        indices.reference_vector_finish,
        indices.reference_vector_get,
    ]) {
        function(name, index)?;
    }
    let c = indices.codecs;
    for ((encode, decode), pair) in
        v1::CODECS.into_iter().zip([c.funcref, c.externref, c.exnref, c.anyref])
    {
        function(encode, pair.encode)?;
        function(decode, pair.decode)?;
    }
    function(v1::RESTORED, on_demand.restored)?;
    function(v1::LEAVE, on_demand.leave)
}
