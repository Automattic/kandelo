//! Library-owned assembly of native providers and serial source rewriting.
//! Analysis supplies an original-index closure. Artifact admission, capability
//! certification and production command-line selection remain separate gates.
use super::*;
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeSet, io::Write};
use wasm_encoder::{ExportKind, reencode::Reencode};

mod abi_marker;
mod catalogs;
mod continuations;
mod emit;
mod entries;
mod input;
mod limits;
mod planning;
mod schedule;
mod sinks;
mod state;
use abi_marker::AbiMarker;
use catalogs::Catalogs;
use entries::EntryBoundaries;
pub use limits::PipelineLimits;
use schedule::Cursor;
use sinks::SinkEntry;
use state::ModuleState;

/// All function and table keys refer to the exact original scan.
#[derive(Default)]
pub struct PipelineOptions {
    pub shared_codecs: bool,
    pub boundaries: BTreeSet<u32>,
    /// Check an existing constant ABI export or add the current one.
    pub side_module: bool,
    /// An explicit process-memory import for a memoryless source. Source
    /// memory zero remains authoritative when the source already has memory.
    pub staging_memory: Option<wasm_encoder::MemoryType>,
    /// Also lower the SDK's guest-local continuations in this pass.
    pub combined: Option<super::combined::CombinedSource>,
    /// Every activation is there only for those continuations: no function
    /// of the program is on a fork path.
    pub continuations_only: bool,
    /// The program has no part in a fork or a side module load, so nothing
    /// but its continuations is lowered (`continuations::plan`).
    pub continuations_alone: bool,
    /// Emit activations without replay code and record a resume map.
    pub on_demand: bool,
}

/// A frozen native rewrite over borrowed, immutable source bytes. This API
/// does not advertise a complete fork artifact to the production host yet.
pub struct NativePipeline<'a> {
    scan: Scan<'a>,
    components: Components<'a>,
    limits: PipelineLimits,
    debug: Option<crate::debug_info::Recorder>,
    resume: Option<crate::resume_map::Recorder>,
}

struct Components<'a> {
    runtime: NativeRuntime,
    activations: NativeActivations<'a>,
    /// `() -> ()`, for the entry of a continuation in a program without
    /// `fork`.
    nullary_type: Option<u32>,
    /// What a fork or a side module load needs, absent when the program has
    /// only guest-local continuations.
    fork: Option<ForkComponents>,
    declarations: FrozenDeclarations,
    module: FrozenModuleDeclarations,
    /// On-demand output's function lookup, the last of the helpers.
    lookup: Option<fork_resume::lookup::Lookup>,
}

struct ForkComponents {
    loader: NativeLegacyLoader,
    loader_activation: Option<NativeLoaderActivation>,
    entries: EntryBoundaries,
    abi_marker: AbiMarker,
    sinks: SinkEntry,
    gc_plan: NativeGcPlan,
    constructors: FrozenGcConstructors,
    gc: NativeGcCodec,
    exception: NativeExceptionCodec,
    state: ModuleState,
    catalogs: Catalogs,
}

impl<'a> NativePipeline<'a> {
    /// Freeze every import, helper, source mapping and module definition before
    /// writing output. The closure must include any legacy loader imports;
    /// generated driver capture is planned in its own small source domain.
    pub fn plan(
        scan: Scan<'a>,
        reaching: ReachingPlan,
        options: PipelineOptions,
        limits: PipelineLimits,
    ) -> Result<Self> {
        let on_demand = options.on_demand;
        let mut components = if options.continuations_alone {
            continuations::plan(&scan, reaching, options, limits)?
        } else {
            planning::plan(&scan, reaching, options, limits)?
        };
        if on_demand {
            export_resume_entities(&scan, &mut components, limits.metadata_bytes)?;
            export_lookup(&scan, &mut components, limits.metadata_bytes)?;
        }
        Ok(Self {
            scan,
            components,
            limits,
            debug: None,
            resume: on_demand.then(Default::default),
        })
    }

    pub fn scan(&self) -> &Scan<'a> {
        &self.scan
    }
    pub fn runtime(&self) -> &NativeRuntime {
        &self.components.runtime
    }
    pub fn activations(&self) -> &NativeActivations<'a> {
        &self.components.activations
    }

    pub(crate) fn enable_debug(
        &mut self,
        rows: usize,
        lines: std::sync::Arc<crate::debug_info::LineTable>,
    ) -> Result<()> {
        self.debug = Some(crate::debug_info::Recorder::new(rows, lines)?);
        Ok(())
    }
    pub(crate) fn take_debug(&mut self) -> Option<crate::debug_info::Recorder> {
        self.debug.take()
    }
    /// What generated code resumes the SDK's guest-local continuations
    /// through, in on-demand output that links them
    /// and in a side module that takes part in the program's.
    pub(crate) fn resume_continuations(&self) -> Result<Option<fork_resume::map::Continuations>> {
        let indices = self.runtime().indices();
        if let Some(library) = indices.library {
            return Ok(Some(fork_resume::map::Continuations {
                dispatcher: None,
                resume: fork_resume::map::ContinuationResume::Frame {
                    restored: library.restored,
                    leave: library.leave,
                    unwind: indices.unwind_tag,
                },
                sites: library.sites,
                cursor: library.cursor_global,
            }));
        }
        let Some((combined, on_demand)) = self
            .runtime()
            .indices()
            .combined
            .and_then(|combined| Some((combined, combined.on_demand?)))
        else {
            return Ok(None);
        };
        Ok(Some(fork_resume::map::Continuations {
            dispatcher: Some(fork_resume::map::Dispatcher {
                enter: if combined.forks {
                    self.components.activations.enter_transport(combined.enter)?
                } else {
                    // No saved frame calls it.
                    combined.enter
                },
                run: on_demand.run,
            }),
            resume: fork_resume::map::ContinuationResume::Frame {
                restored: on_demand.restored,
                leave: on_demand.leave,
                unwind: self.runtime().indices().unwind_tag,
            },
            sites: combined.local_resume_table,
            cursor: on_demand.cursor_global,
        }))
    }
    /// The resume records of an on-demand emission, still Code-relative.
    pub(crate) fn take_resume(&mut self) -> Option<crate::resume_map::Recorder> {
        self.resume.take()
    }

    /// Add an explicitly requested export without changing frozen indices.
    /// Useful for embedding tools and diagnostic replay entry points.
    pub fn export(&mut self, name: &str, kind: ExportKind, index: u32) -> Result<()> {
        let mut module = ModuleDeclarationBuilder::from_frozen(
            &self.scan,
            Some(self.components.runtime.imports_plan()),
            self.components.module.clone(),
            self.limits.metadata_bytes,
        )?;
        module.export(name, kind, index)?;
        self.components.module = module.freeze();
        Ok(())
    }

    /// Write serially through the existing private code/data spools. A writer
    /// failure may leave partial bytes; publication belongs to an atomic file
    /// wrapper. Repeated emission from this frozen plan is deterministic.
    pub fn emit<W: Write>(&mut self, output: &mut W) -> Result<EmitReport> {
        self.emit_with_storage(output, &crate::artifact_io::TemporarySpoolStorage)
    }

    /// Keep section spools within this invocation's private storage owner.
    pub fn emit_with_storage<W: Write>(
        &mut self,
        output: &mut W,
        storage: &dyn crate::artifact_io::SpoolStorage,
    ) -> Result<EmitReport> {
        if let Some(debug) = &mut self.debug {
            debug.reset()?;
        }
        if let Some(resume) = &mut self.resume {
            resume.reset();
        }
        let descriptors = self.components.descriptors()?;
        let bytes = descriptors.iter().try_fold(0usize, |total, (name, data)| {
            total.checked_add(name.len())?.checked_add(data.len())
        });
        ensure!(
            bytes.is_some_and(|bytes| bytes <= self.limits.metadata_bytes),
            "native pipeline descriptors exceed metadata budget"
        );
        for (name, data) in &descriptors {
            // Include the section/name length prefixes before any bytes escape.
            ensure!(
                name.len()
                    .checked_add(data.len())
                    .and_then(|n| n.checked_add(16))
                    .is_some_and(|bytes| bytes <= self.limits.emission.max_metadata_section_bytes),
                "native pipeline descriptor exceeds emission budget"
            );
        }
        let report = emit_remapped_with_storage(
            &self.scan,
            &mut emit::Emitter {
                scan: &self.scan,
                enter: self
                    .components
                    .runtime
                    .indices()
                    .combined
                    .map(|combined| combined.enter_source),
                components: &mut self.components,
                ir: self.limits.activations.ir,
                debug: &mut self.debug,
                resume: &mut self.resume,
            },
            output,
            self.limits.emission,
            storage,
        )?;
        for (name, data) in descriptors {
            let mut section = wasm_encoder::Module::new();
            section.section(&wasm_encoder::CustomSection {
                name: name.into(),
                data: data.into(),
            });
            output.write_all(&section.finish()[8..])?;
        }
        Ok(report)
    }
}

/// The output indices of the source globals generated resume code never needs.
///
/// Generated code copies the bodies of activations, so it reads the globals
/// they name. Of the others, leave out those that only hold an address: a
/// `GOT` slot the loader fills, or a constant, which the linker makes for
/// each exported variable. A C++ library has tens of thousands. Mutable
/// globals stay, because the stack guard, which runs later, adds uses of some.
fn unused_address_globals(
    scan: &Scan<'_>,
    components: &mut Components<'_>,
) -> Result<BTreeSet<u32>> {
    let mut slots = BTreeSet::new();
    let mut imported = 0;
    for payload in wasmparser::Parser::new(0).parse_all(scan.input()) {
        match payload? {
            wasmparser::Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import?;
                    if let wasmparser::TypeRef::Global(ty) = import.ty {
                        if !ty.mutable || import.module.starts_with("GOT.") {
                            slots.insert(imported);
                        }
                        imported += 1;
                    }
                }
            }
            wasmparser::Payload::CodeSectionStart { .. } => break,
            _ => {}
        }
    }
    let types = scan.types.as_ref();
    slots.extend((imported..types.global_count()).filter(|&index| !types.global_at(index).mutable));
    for (function, _) in components.activations.entries() {
        let Some(body) = &scan.functions[function as usize].body else {
            continue;
        };
        let reader = wasmparser::BinaryReader::new(&scan.input()[body.range.clone()], 0);
        for operator in wasmparser::FunctionBody::new(reader).get_operators_reader()? {
            if let wasmparser::Operator::GlobalGet { global_index }
            | wasmparser::Operator::GlobalSet { global_index } = operator?
            {
                slots.remove(&global_index);
            }
        }
    }
    slots
        .into_iter()
        .map(|index| Ok(components.runtime.global_index(index)?))
        .collect()
}

/// Add the function that returns every other function by its index: the
/// catalog of function references, and what code generated to resume this
/// module's frames calls, which includes helpers and imports.
fn export_lookup(scan: &Scan<'_>, components: &mut Components<'_>, budget: usize) -> Result<()> {
    use wasm_encoder::{FuncType, ValType};
    use wasm_posix_program_abi::program_extensions::fork_functions_v1 as v1;
    let imports = components.runtime.imports_plan();
    let mut next = Cursor::new(scan, imports);
    next.advance(&components.declarations)?;
    let lookup = fork_resume::lookup::Lookup::new(next.function, next.function);
    let declarations = FrozenDeclarations::new(
        vec![FuncType::new([ValType::I32], [ValType::FUNCREF])],
        vec![next.ty; lookup.functions() as usize],
        budget,
    )?;
    let mut module =
        ModuleDeclarationBuilder::from_frozen(scan, Some(imports), components.module.clone(), budget)?;
    module.export(v1::LOOKUP, ExportKind::Func, lookup.entry())?;
    module.element(
        ElementMode::Declared,
        ElementValues::Functions(lookup.returned().collect()),
    )?;
    components.module = module.freeze();
    components.declarations =
        FrozenDeclarations::concatenate(&[&components.declarations, &declarations], budget)?;
    components.lookup = Some(lookup);
    Ok(())
}

/// Export the globals, tables, memories and tags by index, so code generated
/// to resume this module's frames can import the same entities.
fn export_resume_entities(
    scan: &Scan<'_>,
    components: &mut Components<'_>,
    budget: usize,
) -> Result<()> {
    use wasm_posix_program_abi::abi;
    let unused = unused_address_globals(scan, components)?;
    let imports = components.runtime.imports_plan();
    let module = &components.module;
    let counts = [
        (
            abi::WPK_FORK_RESUME_GLOBAL_EXPORT_PREFIX,
            ExportKind::Global,
            imports.global_definition_base() + module.global_count(),
        ),
        (
            abi::WPK_FORK_RESUME_TABLE_EXPORT_PREFIX,
            ExportKind::Table,
            imports.table_definition_base() + module.table_count(),
        ),
        (
            abi::WPK_FORK_RESUME_MEMORY_EXPORT_PREFIX,
            ExportKind::Memory,
            imports.memory_definition_base() + module.memory_count(),
        ),
        (
            abi::WPK_FORK_RESUME_TAG_EXPORT_PREFIX,
            ExportKind::Tag,
            imports.tag_definition_base() + module.tag_count(),
        ),
    ];
    let mut builder =
        ModuleDeclarationBuilder::from_frozen(scan, Some(imports), module.clone(), budget)?;
    for (prefix, kind, count) in counts {
        for index in 0..count {
            if matches!(kind, ExportKind::Global) && unused.contains(&index) {
                continue;
            }
            builder.export(&format!("{prefix}{index}"), kind, index)?;
        }
    }
    components.module = builder.freeze();
    Ok(())
}

impl Components<'_> {
    fn descriptors(&self) -> Result<Vec<(&'static str, Vec<u8>)>> {
        self.fork.as_ref().map_or(Ok(Vec::new()), ForkComponents::descriptors)
    }
}

impl ForkComponents {
    fn descriptors(&self) -> Result<Vec<(&'static str, Vec<u8>)>> {
        let mut descriptors = vec![
            (
                crate::module_gc_codec::FORMAT_SECTION,
                self.gc_plan.descriptor()?,
            ),
            (
                crate::module_exception_codec::FORMAT_SECTION,
                self.exception.descriptor()?,
            ),
            (
                wasm_posix_program_abi::abi::WPK_FORK_IMPORTED_GLOBALS_SECTION,
                self.state.roots.imported_globals_descriptor().to_vec(),
            ),
            (
                wasm_posix_program_abi::abi::WPK_FORK_IMPORTED_TABLES_SECTION,
                self.state.tables.imported_tables_descriptor().to_vec(),
            ),
            (
                crate::static_reference_catalog::FORMAT_SECTION,
                self.catalogs.roots.descriptor(),
            ),
        ];
        if let Some(resume) = &self.catalogs.resume {
            descriptors.push((
                crate::instrument::RESUME_CATALOG_SECTION,
                resume.descriptor().to_vec(),
            ));
        }
        if let Some(data) = self.sinks.descriptor() {
            descriptors.push((crate::instrument::BOUNDARIES_SECTION, data.to_vec()));
        }
        Ok(descriptors)
    }
}
