//! Original identities are frozen after executable helper indices settle.
use super::*;

pub(super) struct Catalogs {
    pub roots: NativeStaticRoots,
    /// The replay resume thunks by ordinal. On-demand output has none.
    pub resume: Option<NativeResumeCatalog>,
}
impl Catalogs {
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        scan: &Scan<'_>,
        runtime: &mut NativeRuntime,
        bootstrap: &FrozenModuleBootstrap,
        activations: &NativeActivations<'_>,
        generated: Option<NativeActivationEntry>,
        module: &mut ModuleDeclarationBuilder<'_, '_>,
        cursor: &mut Cursor,
        limits: PipelineLimits,
        on_demand: bool,
    ) -> Result<Self> {
        let imports = runtime.imports_plan().clone();
        let roots = StaticRootPlan::discover(scan, limits.static_roots)?.freeze(
            scan,
            Some(&imports),
            runtime,
            module,
            cursor.ty,
            cursor.function,
        )?;
        cursor.advance(roots.declarations())?;
        declare_function_catalog(
            scan,
            runtime,
            module,
            bootstrap.parent,
            limits.metadata_bytes,
        )?;
        // WHY no catalog on demand: the host resumes an on-demand program's
        // frames through generated code and never reads replay thunks. The
        // staged loader's driver is still emitted for replay only, so an
        // on-demand stack holding it fails at generation, where its ordinal
        // has no resume map entry.
        let resume = if on_demand {
            None
        } else {
            let entries = activations
                .entries()
                .map(|(_, entry)| entry.resume.map(|resume| (entry.ordinal, resume)))
                .chain(generated.map(|entry| entry.resume.map(|resume| (entry.ordinal, resume))))
                .collect::<Option<Vec<_>>>()
                .context("a replay activation has no resume thunk")?;
            Some(NativeResumeCatalog::declare(
                entries,
                module,
                limits.metadata_bytes,
            )?)
        };
        Ok(Self { roots, resume })
    }
}
