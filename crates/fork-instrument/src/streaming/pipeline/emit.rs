//! Emission consumes frozen helpers and drops each original body before the
//! next decode. Every source body receives constructor and module-state hooks.
use super::*;
use wasm_encoder::{
    Function, Instruction,
    reencode::{Error, Reencode},
};

pub(super) struct Emitter<'s, 'a> {
    pub scan: &'s Scan<'a>,
    pub components: &'s mut Components<'a>,
    /// The source index of the continuations' `enter_v3`.
    pub enter: Option<u32>,
    pub ir: IrLimits,
    pub debug: &'s mut Option<crate::debug_info::Recorder>,
    pub resume: &'s mut Option<crate::resume_map::Recorder>,
}
macro_rules! remap {
    ($name:ident, $($field:ident).+) => {
        fn $name(&mut self, source: u32) -> Result<u32, Error<Self::Error>> {
            self.$($field).+.$name(source)
        }
    };
}
impl Reencode for Emitter<'_, '_> {
    type Error = ImportIndexError;
    remap!(function_index, components.runtime);
    remap!(table_index, components.runtime);
    remap!(memory_index, components.runtime);
    remap!(global_index, components.runtime);
    remap!(tag_index, components.runtime);
    fn parse_export_section(
        &mut self,
        exports: &mut wasm_encoder::ExportSection,
        section: wasmparser::ExportSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        let combined = self.components.runtime.combined().is_some();
        for export in section {
            let export = export?;
            // This pass consumes the provider's private link symbols.
            if !(combined && export.name.starts_with(super::super::combined::PREFIX)) {
                self.parse_export(exports, export)?;
            }
        }
        Ok(())
    }
}
impl FunctionTransform for Emitter<'_, '_> {
    fn place_function(&mut self, code_relative_body_start: u64) -> Result<()> {
        if let Some(debug) = self.debug {
            debug.place_function(code_relative_body_start)?;
        }
        if let Some(resume) = self.resume {
            resume.place_function(code_relative_body_start)?;
        }
        Ok(())
    }
    fn defer_module_initializers(&self) -> bool {
        // A forked child restores memory and tables instead.
        self.components.fork.is_some()
    }
    fn imports(&self) -> Option<&FrozenImports> {
        Some(self.components.runtime.imports_plan())
    }
    fn declarations(&self) -> Option<&FrozenDeclarations> {
        Some(&self.components.declarations)
    }
    fn module_declarations(&self) -> Option<&FrozenModuleDeclarations> {
        Some(&self.components.module)
    }
    fn function_ir_limits(&self) -> Option<IrLimits> {
        Some(self.ir)
    }
    fn transform_ir(&mut self, source: &FunctionIr<'_>, limit: usize) -> Result<Function> {
        if let Some(combined) = self.components.runtime.combined() {
            // The provider's unwind and rewind placeholders become calls to
            // the local controls.
            let output = source.function;
            if let Some((target, params)) = combined.alias(output) {
                return Ok(super::super::combined::CombinedRuntime::emit_alias(
                    target, params,
                ));
            }
        }
        let components = &mut self.components;
        if let Some(nullary) = components.nullary_type
            && self.enter == Some(source.function)
        {
            let call = source.instructions.iter().find_map(|source| match source.operation {
                wasmparser::Operator::CallIndirect { type_index, table_index } => {
                    Some((type_index, table_index))
                }
                _ => None,
            });
            let (ty, table) = call.context("the continuation entry call is missing")?;
            return Ok(super::super::combined::emit_enter(
                &components.runtime.indices(),
                components.runtime.type_index(ty)?,
                components.runtime.table_index(table)?,
                nullary,
            ));
        }
        components.activations.emit_function(
            self.scan,
            source,
            &mut Sources {
                runtime: &mut components.runtime,
                fork: components.fork.as_ref(),
                guards: None,
                debug: self.debug.as_mut(),
                resume: self.resume.as_mut(),
            },
            limit,
        )
    }
    fn emit_helper(&mut self, mut ordinal: u32, limit: usize) -> Result<Function> {
        let components = &self.components;
        ensure!(
            ordinal < components.declarations.function_count(),
            "unknown native pipeline helper"
        );
        if let Some(lookup) = &components.lookup {
            let first = components.declarations.function_count() - lookup.functions();
            if let Some(ordinal) = ordinal.checked_sub(first) {
                return Ok(lookup.body(ordinal));
            }
        }
        macro_rules! stage {
            ($declarations:expr, $body:expr) => {
                if ordinal < $declarations.function_count() {
                    return $body;
                }
                ordinal -= $declarations.function_count();
            };
        }
        stage!(
            components.runtime.function_declarations(),
            components.runtime.emit_control(ordinal, limit)
        );
        let Some(fork) = &components.fork else {
            return components.activations.emit_helper(ordinal, limit);
        };
        if ordinal < fork.loader.declarations().function_count() {
            if ordinal == 0
                && let Some(activation) = &fork.loader_activation
            {
                let (function, record) = activation.emit_driver(&fork.loader, limit)?;
                if let Some(record) = record {
                    let driver = fork
                        .loader
                        .driver
                        .context("an on-demand loader activation has no driver")?;
                    self.resume
                        .as_mut()
                        .context("on-demand loader driver emitted without a resume recorder")?
                        .record(driver, record)?;
                }
                return Ok(function);
            }
            return fork.loader.emit_helper(ordinal, limit);
        }
        ordinal -= fork.loader.declarations().function_count();
        stage!(
            fork.constructors.declarations(),
            fork.constructors.emit_helper(ordinal, &fork.gc_plan, limit)
        );
        stage!(
            fork.gc.declarations(),
            fork.gc.emit_helper(ordinal, &fork.gc_plan, limit)
        );
        stage!(
            fork.exception.declarations(),
            fork.exception.emit_helper(ordinal, limit)
        );
        let state_count = fork
            .state
            .declarations()
            .iter()
            .map(|part| part.function_count())
            .sum::<u32>();
        if ordinal < state_count {
            return fork.state.emit_helper(ordinal, limit);
        }
        ordinal -= state_count;
        stage!(
            components.activations.declarations(),
            components.activations.emit_helper(ordinal, limit)
        );
        if let Some(activation) = &fork.loader_activation {
            stage!(
                activation.declarations(),
                activation.emit_helper(ordinal, limit)
            );
        }
        stage!(
            fork.abi_marker.declarations(),
            fork.abi_marker.emit_helper(ordinal, limit)
        );
        stage!(
            fork.entries.declarations(),
            fork.entries.emit_helper(ordinal, limit)
        );
        stage!(
            fork.sinks.declarations(),
            fork.sinks.emit_helper(ordinal, limit)
        );
        fork.catalogs.roots.emit_helper(ordinal, limit)
    }
}

struct Sources<'a> {
    runtime: &'a mut NativeRuntime,
    fork: Option<&'a ForkComponents>,
    /// Set only for a body emitted without continuation code.
    guards: Option<GuardPlan>,
    debug: Option<&'a mut crate::debug_info::Recorder>,
    resume: Option<&'a mut crate::resume_map::Recorder>,
}
impl Reencode for Sources<'_> {
    type Error = ImportIndexError;
    remap!(function_index, runtime);
    remap!(table_index, runtime);
    remap!(memory_index, runtime);
    remap!(global_index, runtime);
    remap!(tag_index, runtime);
    remap!(type_index, runtime);
    remap!(data_index, runtime);
    remap!(element_index, runtime);
}
impl NativeSourceHooks for Sources<'_> {
    fn begin_plain_function(&mut self, body: &FunctionIr<'_>) {
        self.guards = self.fork.map(|fork| fork.state.rewrites.plan_guards(body));
    }
    fn record_activation_resume(
        &mut self,
        function: u32,
        record: crate::streaming::ActivationResumeRecord,
    ) -> Result<()> {
        let output = self
            .runtime
            .function_index(function)
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        self.resume
            .as_mut()
            .ok_or_else(|| {
                anyhow::anyhow!("on-demand activation emitted without a resume recorder")
            })?
            .record(output, record)
    }
    fn record_source_range(
        &mut self,
        source: &SourceInstruction<'_>,
        start: usize,
        end: usize,
    ) -> Result<()> {
        if let Some(debug) = &mut self.debug {
            debug.record(source.point.offset, start, end)?;
        }
        Ok(())
    }
    fn emit_native_source(
        &mut self,
        source: &SourceInstruction<'_>,
        instruction: Instruction<'_>,
        output: &mut Function,
        limit: usize,
    ) -> Result<()> {
        let Some(fork) = self.fork else {
            let start = output.byte_len();
            output.instruction(&instruction);
            ensure!(output.byte_len() <= limit, "encoded function exceeds output budget");
            return self.record_source_range(source, start, output.byte_len());
        };
        let instruction = match fork
            .constructors
            .replacement(&fork.gc_plan, &source.operation)?
        {
            Some(helper) => Instruction::Call(helper),
            None => instruction,
        };
        let range = fork.state.rewrites.emit_planned_source_range(
            source,
            instruction,
            output,
            limit,
            self.guards.as_ref(),
        )?;
        self.record_source_range(source, range.start, range.end)
    }
}
