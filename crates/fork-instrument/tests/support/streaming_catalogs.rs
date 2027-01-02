//! Original identity catalogs appended after all executable helper schedules.
use fork_instrument::{static_reference_catalog, streaming::*};
use wasm_encoder::Function;

pub struct Components {
    pub roots: NativeStaticRoots,
}
impl Components {
    pub fn plan(
        scan: &Scan<'_>,
        runtime: &mut NativeRuntime,
        bootstrap: &FrozenModuleBootstrap,
        module: &mut ModuleDeclarationBuilder<'_, '_>,
        first_type: u32,
        first_function: u32,
    ) -> Self {
        let imports = runtime.imports_plan().clone();
        let roots = StaticRootPlan::discover(scan, Default::default())
            .unwrap()
            .freeze(
                scan,
                Some(&imports),
                runtime,
                module,
                first_type,
                first_function,
            )
            .unwrap();
        declare_function_catalog(scan, runtime, module, bootstrap.parent, 1 << 20).unwrap();
        Self { roots }
    }
    pub fn declarations(&self) -> &FrozenDeclarations {
        self.roots.declarations()
    }
    pub fn descriptor(&self) -> (&'static str, Vec<u8>) {
        (static_reference_catalog::FORMAT_SECTION, self.roots.descriptor())
    }
    pub fn emit_helper(&self, ordinal: u32, limit: usize) -> anyhow::Result<Function> {
        self.roots.emit_helper(ordinal, limit)
    }
}
