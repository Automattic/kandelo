//! Freeze bootstrap, roots, sparse tables and their source barriers together.
use super::*;

pub(super) struct ModuleState {
    pub bootstrap: FrozenModuleBootstrap,
    pub roots: NativeRootState,
    pub tables: NativeTableState,
    pub rewrites: FrozenStateRewrites,
    pub entry_points: NativeModuleState,
    /// Tables whose reads (`call_indirect`, `table.get`, `table.size`)
    /// reconcile first. See `guarded_tables`.
    pub guarded: BTreeSet<u32>,
}

/// The synchronized tables whose reads need a reconcile barrier.
///
/// WHY: each pthread Worker has its own copy of a table, and a barrier
/// brings it up to date before a read could reach a slot another thread
/// mapped (docs/fork-instrumentation.md, "Fork sinks and compiler facts").
/// An executable with no resumable function cannot fork, and one that does
/// not import `kernel.kernel_clone` cannot start a thread. Such a program
/// runs on one Worker for its whole life, and the loader writes that
/// Worker's table directly when it maps a module, so its reads need no
/// barrier. Each barrier costs an indirect call two helper calls and an
/// atomic load. Table writes keep their markers either way. A side module
/// cannot know whether its process starts threads, so all of its
/// synchronized tables stay guarded.
fn guarded_tables(
    scan: &Scan<'_>,
    side_module: bool,
    resumable: bool,
    synchronized: BTreeSet<u32>,
) -> BTreeSet<u32> {
    let starts_threads = scan
        .functions
        .iter()
        .filter_map(|f| f.import.as_ref())
        .any(|(module, name)| module == "kernel" && name == "kernel_clone");
    if side_module || resumable || starts_threads {
        synchronized
    } else {
        BTreeSet::new()
    }
}

impl ModuleState {
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        scan: &Scan<'_>,
        runtime: &mut NativeRuntime,
        records: &RootStateImports,
        table_imports: &TableStateImports,
        module: &mut ModuleDeclarationBuilder<'_, '_>,
        cursor: &mut Cursor,
        limits: PipelineLimits,
        side_module: bool,
        resumable: bool,
    ) -> Result<Self> {
        let imports = runtime.imports_plan().clone();
        let bootstrap = ModuleBootstrapPlan::discover(scan, limits.bootstrap)?.freeze(
            scan,
            Some(&imports),
            runtime,
            module,
            cursor.ty,
            cursor.function,
        )?;
        cursor.advance(bootstrap.declarations())?;
        let roots = NativeRootState::plan(
            scan,
            &SourceTypes::new(scan),
            runtime,
            records,
            &bootstrap,
            module,
            cursor.ty,
            cursor.function,
            limits.roots,
        )?;
        cursor.advance(roots.declarations())?;
        let tables = NativeTableState::plan(
            scan,
            runtime,
            records,
            table_imports,
            module,
            cursor.ty,
            cursor.function,
            limits.tables,
        )?;
        cursor.advance(tables.declarations())?;
        let guarded = guarded_tables(scan, side_module, resumable, tables.synchronized_tables());
        let rewrites = StateRewrites::discover(
            scan,
            guarded.clone(),
            None,
            limits.state_rewrite_work,
        )?
        .freeze(
            scan,
            runtime,
            cursor.ty,
            cursor.function,
            StateHooks {
                mutation_begin: tables.mutation_begin,
                guard: tables.inline_guard(),
                tables: tables.markers(),
                private: tables.private_tables(),
                data: roots.data_drop_bits()?,
                elements: roots.element_drop_bits()?,
            },
            limits.metadata_bytes,
        )?;
        cursor.advance(rewrites.declarations())?;
        let entry_points = NativeModuleState::compose(
            &roots,
            &tables,
            &bootstrap,
            module,
            cursor.ty,
            cursor.function,
        )?;
        cursor.advance(entry_points.declarations())?;
        Ok(Self {
            bootstrap,
            roots,
            tables,
            rewrites,
            entry_points,
            guarded,
        })
    }
    pub fn declarations(&self) -> [&FrozenDeclarations; 5] {
        [
            self.bootstrap.declarations(),
            self.roots.declarations(),
            self.tables.declarations(),
            self.rewrites.declarations(),
            self.entry_points.declarations(),
        ]
    }
    pub fn emit_helper(&self, mut ordinal: u32, limit: usize) -> Result<wasm_encoder::Function> {
        macro_rules! stage {
            ($stage:expr) => {
                if ordinal < $stage.declarations().function_count() {
                    return $stage.emit_helper(ordinal, limit);
                }
                ordinal -= $stage.declarations().function_count();
            };
        }
        stage!(self.bootstrap);
        stage!(self.roots);
        stage!(self.tables);
        stage!(self.rewrites);
        self.entry_points.emit_helper(ordinal, limit)
    }
}
