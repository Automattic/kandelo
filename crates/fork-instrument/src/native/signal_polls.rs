//! Lower polls in SDK-designated guest functions before discovering fork edges.
//! The slow call sits outside the source loop. Rewind can enter the slow arm
//! directly, without rechecking pending work or adding replay to each backedge.
use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
};

use anyhow::{Context, Result, bail, ensure};
use wasm_encoder::{
    BlockType, ExportSection, FuncType, Function, Instruction, MemArg,
    reencode::{self, Reencode},
};
use wasm_posix_program_abi::program_extensions::signal_safepoint_v1;
use wasmparser::{CompositeInnerType, ExternalKind, Parser, Payload, TypeRef};

use crate::{
    artifact_io::{ArtifactSpool, MappedArtifact},
    native::Limits,
    streaming::{FrozenDeclarations, FunctionTransform, SourceTypes, emit_remapped, scan},
};

const TARGET_PREFIX: &str = "__kandelo_async_poll_";
const HANDLER: &str = "__kandelo_signal_safepoint";

pub(super) fn prepare(input: &[u8], limits: Limits) -> Result<Option<MappedArtifact>> {
    let mut targets = BTreeSet::new();
    let mut handler = None;
    let mut channel = None;
    for payload in Parser::new(0).parse_all(input) {
        match payload? {
            Payload::ImportSection(imports) => {
                for (index, import) in imports
                    .into_imports()
                    .filter_map(|import| match import {
                        Ok(import) if matches!(import.ty, TypeRef::Global(_)) => Some(Ok(import)),
                        Err(error) => Some(Err(error)),
                        _ => None,
                    })
                    .enumerate()
                {
                    let import = import?;
                    if import.module == "env" && import.name == "__channel_base" {
                        channel = Some(u32::try_from(index)?);
                    }
                }
            }
            Payload::ExportSection(exports) => {
                for export in exports {
                    let export = export?;
                    if export.name.starts_with(TARGET_PREFIX) || export.name == HANDLER {
                        ensure!(
                            export.kind == ExternalKind::Func,
                            "signal poll export must name a function"
                        );
                        if export.name == HANDLER {
                            handler = Some(export.index);
                        } else {
                            targets.insert(export.index);
                        }
                    }
                }
                break;
            }
            Payload::CodeSectionStart { .. } | Payload::End(_) => break,
            _ => {}
        }
    }
    if targets.is_empty() {
        return Ok(None);
    }

    let handler = handler.context("signal polls require the libc safepoint export")?;
    let channel = channel.context("signal polls require an exact channel base import")?;
    crate::native::reject_instrumented_input(input)?;
    let scan = scan(input)?;
    ensure!(
        scan.start.is_none_or(|start| !targets.contains(&start)),
        "signal polls require an initialized task channel"
    );
    ensure!(
        !targets.contains(&handler),
        "the signal trampoline cannot poll itself"
    );
    ensure!(
        targets
            .iter()
            .all(|&index| scan.functions[index as usize].body.is_some()),
        "signal polls require local guest functions"
    );
    let types = scan.types.as_ref();
    let handler_type = types.core_type_at_in_module(scan.functions[handler as usize].ty);
    let CompositeInnerType::Func(handler_signature) =
        &types.get(handler_type).unwrap().composite_type.inner
    else {
        bail!("invalid signal safepoint type")
    };
    ensure!(
        scan.functions[handler as usize].body.is_some()
            && handler_signature.params().is_empty()
            && handler_signature.results().is_empty(),
        "signal polls require a local () -> () trampoline"
    );
    ensure!(
        types.memory_count() == 1 && types.memory_at(0).shared,
        "signal polls require one shared process memory"
    );

    let source_types = SourceTypes::new(&scan);
    let type_count = types.core_type_count_in_module();
    let mut loop_inputs = BTreeMap::new();
    let mut loop_types = Vec::<FuncType>::new();
    for &target in &targets {
        let range = scan.functions[target as usize]
            .body
            .as_ref()
            .unwrap()
            .range
            .clone();
        let body = wasmparser::FunctionBody::new(wasmparser::BinaryReader::new(
            &input[range.clone()],
            range.start,
        ));
        for op in body.get_operators_reader()? {
            let wasmparser::Operator::Loop {
                blockty: wasmparser::BlockType::FuncType(index),
            } = op?
            else {
                continue;
            };
            if loop_inputs.contains_key(&index) {
                continue;
            }
            let ty = types.core_type_at_in_module(index);
            let CompositeInnerType::Func(signature) = &types.get(ty).unwrap().composite_type.inner
            else {
                bail!("invalid signal poll loop type")
            };
            let params = signature.params();
            let work = if params.is_empty() {
                BlockType::Empty
            } else {
                let work_index = type_count
                    .checked_add(u32::try_from(loop_types.len())?)
                    .context("signal poll block type index overflow")?;
                let mut mapper = reencode::RoundtripReencoder;
                let params = params
                    .iter()
                    .map(|&ty| source_types.value_type(&mut mapper, ty))
                    .collect::<Result<Vec<_>>>()?;
                loop_types.push(FuncType::new(params.clone(), params));
                BlockType::FunctionType(work_index)
            };
            loop_inputs.insert(index, work);
        }
    }
    let declarations =
        FrozenDeclarations::new(loop_types, Vec::new(), limits.pipeline.metadata_bytes)?;
    let mut encoder = Polls {
        targets,
        handler,
        channel,
        loop_inputs,
        declarations,
    };
    let mut output = ArtifactSpool::new(limits.output_bytes)?;
    emit_remapped(&scan, &mut encoder, &mut output, limits.pipeline.emission)?;
    let transformed = output.freeze()?;
    crate::native::validate(transformed.bytes()).context("validate signal safepoint polls")?;
    Ok(Some(transformed))
}

struct Polls {
    targets: BTreeSet<u32>,
    handler: u32,
    channel: u32,
    loop_inputs: BTreeMap<u32, BlockType>,
    declarations: FrozenDeclarations,
}

impl Polls {
    fn load_work(&self, output: &mut Function) {
        output.instruction(&Instruction::GlobalGet(self.channel));
        output.instruction(&Instruction::I32AtomicLoad(MemArg {
            offset: u64::from(signal_safepoint_v1::WORK_OFFSET),
            align: 2,
            memory_index: 0,
        }));
    }
}

impl Reencode for Polls {
    type Error = Infallible;

    fn parse_export_section(
        &mut self,
        output: &mut ExportSection,
        source: wasmparser::ExportSectionReader<'_>,
    ) -> Result<(), reencode::Error<Self::Error>> {
        for export in source {
            let export = export?;
            if !export.name.starts_with(TARGET_PREFIX) {
                self.parse_export(output, export)?;
            }
        }
        Ok(())
    }
}

/// A source loop adds three surrounding controls. Branches that leave it
/// cross those controls, while a branch to its header keeps the same depth.
fn mapped_depth(depth: &mut u32, controls: &[bool]) -> Result<()> {
    ensure!(
        *depth as usize <= controls.len(),
        "invalid source branch depth"
    );
    let extra = controls
        .iter()
        .rev()
        .take(*depth as usize)
        .filter(|&&poll| poll)
        .count();
    *depth = depth
        .checked_add(
            u32::try_from(extra)?
                .checked_mul(3)
                .context("signal poll branch depth overflow")?,
        )
        .context("signal poll branch depth overflow")?;
    Ok(())
}

impl FunctionTransform for Polls {
    fn declarations(&self) -> Option<&FrozenDeclarations> {
        Some(&self.declarations)
    }

    fn transform_body(
        &mut self,
        index: u32,
        body: wasmparser::FunctionBody<'_>,
        limit: usize,
    ) -> Result<Function> {
        if !self.targets.contains(&index) {
            return reencode::RoundtripReencoder.transform_body(index, body, limit);
        }
        let mut output = self.new_function_with_parsed_locals(&body)?;
        self.load_work(&mut output);
        output.instruction(&Instruction::If(BlockType::Empty));
        output.instruction(&Instruction::Call(self.handler));
        output.instruction(&Instruction::End);

        let mut controls = Vec::new();
        for op in body.get_operators_reader()? {
            let mut instruction = self.instruction(op?)?;
            match &mut instruction {
                Instruction::Loop(block) => {
                    let inputs = match block {
                        BlockType::FunctionType(index) => self.loop_inputs[index],
                        _ => BlockType::Empty,
                    };
                    output.instruction(&Instruction::Block(*block)); // exit
                    output.instruction(&Instruction::Loop(*block)); // retry
                    output.instruction(&Instruction::Block(inputs)); // slow arm inputs
                    output.instruction(&instruction); // original loop
                    self.load_work(&mut output);
                    output.instruction(&Instruction::BrIf(1));
                    controls.push(true);
                }
                Instruction::End => {
                    output.instruction(&Instruction::End);
                    if controls.pop() == Some(true) {
                        output.instruction(&Instruction::Br(2)); // exit on fallthrough
                        output.instruction(&Instruction::End); // slow arm inputs
                        output.instruction(&Instruction::Call(self.handler));
                        output.instruction(&Instruction::Br(0)); // retry with the same inputs
                        output.instruction(&Instruction::End); // retry
                        output.instruction(&Instruction::End); // exit
                    }
                }
                _ => {
                    match &mut instruction {
                        Instruction::Block(_) | Instruction::If(_) => controls.push(false),
                        Instruction::TryTable(_, catches) => {
                            for catch in catches.to_mut() {
                                use wasm_encoder::Catch::*;
                                match catch {
                                    One { label, .. }
                                    | OneRef { label, .. }
                                    | All { label }
                                    | AllRef { label } => mapped_depth(label, &controls)?,
                                }
                            }
                            controls.push(false);
                        }
                        Instruction::Br(depth)
                        | Instruction::BrIf(depth)
                        | Instruction::BrOnNull(depth)
                        | Instruction::BrOnNonNull(depth)
                        | Instruction::BrOnCast {
                            relative_depth: depth,
                            ..
                        }
                        | Instruction::BrOnCastFail {
                            relative_depth: depth,
                            ..
                        } => mapped_depth(depth, &controls)?,
                        Instruction::BrTable(targets, default) => {
                            for depth in targets.to_mut() {
                                mapped_depth(depth, &controls)?;
                            }
                            mapped_depth(default, &controls)?;
                        }
                        Instruction::Try(_)
                        | Instruction::Delegate(_)
                        | Instruction::Rethrow(_) => {
                            bail!("signal poll targets cannot use legacy exception handling")
                        }
                        _ => {}
                    }
                    output.instruction(&instruction);
                }
            }
            ensure!(
                output.byte_len() <= limit,
                "signal poll function exceeds streaming output budget"
            );
        }
        ensure!(
            controls.is_empty(),
            "unclosed control in signal poll target"
        );
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmparser::Operator;

    #[test]
    fn typed_loop_keeps_its_input_and_remaps_the_exit_branch() -> Result<()> {
        for (pointer, memory) in [
            ("i32", "(memory 2 3 shared)"),
            ("i64", "(memory i64 2 3 shared)"),
        ] {
            let bytes = wat::parse_str(format!(
                r#"
                (module
                  (import "env" "__channel_base" (global {pointer}))
                  {memory}
                  (func (export "__kandelo_signal_safepoint") nop)
                  (func (export "__kandelo_async_poll_probe") (param i32) (result i32)
                    block (result i32)
                      local.get 0
                      loop (param i32) (result i32)
                        i32.const 1
                        i32.sub
                        local.tee 0
                        local.get 0
                        i32.eqz
                        br_if 1
                        br 0
                      end
                    end))
            "#
            ))?;
            let transformed = prepare(&bytes, Limits::default())?.unwrap();
            let probe = Parser::new(0)
                .parse_all(transformed.bytes())
                .filter_map(|payload| match payload.unwrap() {
                    Payload::CodeSectionEntry(body) => Some(body),
                    _ => None,
                })
                .nth(1)
                .unwrap();
            let operations = probe
                .get_operators_reader()?
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(
                operations
                    .iter()
                    .filter(|op| matches!(op, Operator::I32AtomicLoad { .. }))
                    .count(),
                2
            );
            assert!(
                operations
                    .iter()
                    .any(|op| matches!(op, Operator::BrIf { relative_depth: 4 }))
            );
            assert!(operations.windows(4).any(|ops| matches!(
                ops,
                [
                    Operator::End,
                    Operator::Br { relative_depth: 2 },
                    Operator::End,
                    Operator::Call { function_index: 0 },
                ]
            )));
        }
        Ok(())
    }
}
