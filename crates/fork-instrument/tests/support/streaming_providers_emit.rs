//! One-body emission for the shared real-provider test factory.
use super::{roots, tables};
use fork_instrument::streaming::*;
use wasm_encoder::{
    Function,
    reencode::{Error, Reencode},
};
pub(super) struct Provider {
    pub(super) runtime: NativeRuntime,
    pub(super) exception: NativeExceptionCodec,
    pub(super) first_exception: u32,
    pub(super) roots: roots::Components,
    pub(super) tables: tables::Components,
    pub(super) declarations: FrozenDeclarations,
    pub(super) module: FrozenModuleDeclarations,
}
macro_rules! remap {
    ($name:ident) => {
        fn $name(&mut self, source: u32) -> Result<u32, Error<Self::Error>> {
            self.runtime.$name(source)
        }
    };
}
impl Reencode for Provider {
    type Error = ImportIndexError;
    remap!(function_index);
    remap!(table_index);
    remap!(memory_index);
    remap!(global_index);
    remap!(tag_index);
}
impl FunctionTransform for Provider {
    fn defer_module_initializers(&self) -> bool {
        true
    }
    fn imports(&self) -> Option<&FrozenImports> {
        Some(self.runtime.imports_plan())
    }
    fn declarations(&self) -> Option<&FrozenDeclarations> {
        Some(&self.declarations)
    }
    fn module_declarations(&self) -> Option<&FrozenModuleDeclarations> {
        Some(&self.module)
    }
    fn function_ir_limits(&self) -> Option<IrLimits> {
        Some(Default::default())
    }
    fn transform_ir(&mut self, source: &FunctionIr<'_>, limit: usize) -> anyhow::Result<Function> {
        let mut output = self.runtime.new_function_with_parsed_locals(&source.source)?;
        for instruction in &source.instructions {
            let operation = self.runtime.instruction(instruction.operation.clone())?;
            self.tables.rewrites.emit_source(instruction, operation, &mut output, limit)?;
        }
        Ok(output)
    }
    fn emit_helper(&mut self, ordinal: u32, limit: usize) -> anyhow::Result<Function> {
        if ordinal < self.first_exception {
            return self.runtime.emit_control(ordinal, limit);
        }
        let mut ordinal = ordinal - self.first_exception;
        for (count, helper) in [
            (self.exception.declarations().function_count(), &(|n| self.exception.emit_helper(n, limit)) as &dyn Fn(u32) -> _),
            (self.roots.declarations.function_count(), &|n| self.roots.emit_helper(n, limit)),
            (self.tables.declarations.function_count(), &|n| self.tables.emit_helper(n, limit)),
        ] {
            if ordinal < count {
                return helper(ordinal);
            }
            ordinal -= count;
        }
        anyhow::bail!("unknown helper")
    }
}
