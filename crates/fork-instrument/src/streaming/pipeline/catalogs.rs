//! Original identities are frozen after executable helper indices settle.
use super::*;

pub(super) struct Catalogs {
    pub roots: NativeStaticRoots,
}
impl Catalogs {
    pub fn plan(
        scan: &Scan<'_>,
        runtime: &mut NativeRuntime,
        bootstrap: &FrozenModuleBootstrap,
        module: &mut ModuleDeclarationBuilder<'_, '_>,
        cursor: &mut Cursor,
        limits: PipelineLimits,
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
        // WHY no catalog of functions: the host looks them up through code
        // (`export_lookup`).
        Ok(Self { roots })
    }
}
