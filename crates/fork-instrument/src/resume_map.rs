//! The resume map of an on-demand fork artifact: where generated resume code
//! re-enters each activation. The format is declared next to
//! `WPK_FORK_RESUME_MAP_SECTION` in `wasm-posix-program-abi`; the design is in
//! `docs/plans/2026-12-18-on-demand-fork-resume-design.md`.
//!
//! Emission records offsets relative to each emitted body. [`Recorder`] makes
//! them Code-section relative as the bodies are placed, [`ResumeMap`] turns
//! them into module offsets so later rewrites that move code (the
//! shadow-stack guard) can translate them, and [`attach`] writes them
//! relative to the bodies of the final module through
//! `fork_resume::map::encode`, after narrowing the functions table to what
//! generated code can call. The map holds only where each call is: the
//! generator finds the code that rebuilds a frame's operand stack by itself,
//! and [`attach`] checks that it finds what was emitted.
use crate::streaming::{ActivationResumeRecord, ResumeField, ResumeSlot};
use fork_resume::map;
use anyhow::{Context, Result, ensure};
use wasm_encoder::{Encode, ValType};
use wasm_posix_program_abi::abi;
use wasmparser::{Parser, Payload};

/// One activation, with offsets in the coordinate space its stage uses.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Final function index.
    pub function: u32,
    pub record: ActivationResumeRecord,
    /// `[restore_start, call_end]` per call ordinal.
    pub calls: Vec<[u64; 2]>,
    /// `[restore_start, enter_start]` per region landing.
    pub regions: Vec<[u64; 2]>,
}

/// Collects records while bodies are emitted. Offsets are made Code-section
/// relative when the emitter places each body.
#[derive(Default)]
pub struct Recorder {
    pending: Option<(u32, ActivationResumeRecord)>,
    entries: Vec<Entry>,
}

impl Recorder {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    /// `function` is the final index of the body being emitted.
    pub fn record(&mut self, function: u32, record: ActivationResumeRecord) -> Result<()> {
        ensure!(self.pending.is_none(), "two resume records for one body");
        self.pending = Some((function, record));
        Ok(())
    }
    /// Called once per source body, after its size prefix is written.
    pub fn place_function(&mut self, code_relative_body_start: u64) -> Result<()> {
        let Some((function, record)) = self.pending.take() else {
            return Ok(());
        };
        let at = |offset: u32| {
            code_relative_body_start
                .checked_add(u64::from(offset))
                .context("resume map offset overflow")
        };
        let calls = record
            .dispatch
            .calls
            .iter()
            .map(|call| {
                let [restore, end] = call.context("unrecorded on-demand call")?;
                Ok([at(restore)?, at(end)?])
            })
            .collect::<Result<_>>()?;
        let regions = record
            .dispatch
            .regions
            .iter()
            .map(|&[restore, enter]| Ok([at(restore)?, at(enter)?]))
            .collect::<Result<_>>()?;
        self.entries.push(Entry {
            function,
            record,
            calls,
            regions,
        });
        Ok(())
    }
    /// Make the offsets absolute in `module`, the bytes the bodies were
    /// placed in (possibly with sections added around the Code section).
    /// `accessors` are the final indices of the program's memory accessors.
    /// A module with no activations, such as a library that never reaches
    /// fork, still gets a map: every on-demand module carries one.
    pub fn finish(
        self,
        module: &[u8],
        accessors: Option<[u32; abi::WPK_FORK_RESUME_MAP_ACCESSORS]>,
        continuations: Option<map::Continuations>,
    ) -> Result<ResumeMap> {
        ensure!(self.pending.is_none(), "unplaced resume record");
        let base = crate::debug_info::code_offset(module)?;
        let mut map = ResumeMap {
            accessors: accessors.context("on-demand output has no memory accessors")?,
            continuations,
            entries: self.entries,
        };
        map.translate(|offset| base + offset);
        Ok(map)
    }
}

/// Every on-demand activation of one module, with module offsets.
#[derive(Clone, Debug)]
pub struct ResumeMap {
    /// Final function indices of the memory accessors, in header order.
    pub accessors: [u32; abi::WPK_FORK_RESUME_MAP_ACCESSORS],
    /// What the program's guest-local continuations resume through.
    pub continuations: Option<map::Continuations>,
    pub entries: Vec<Entry>,
}

impl ResumeMap {
    /// The largest payload of any entry, which the resume header records.
    pub fn largest_payload(&self) -> u32 {
        self.entries
            .iter()
            .map(|entry| entry.record.payload_size)
            .max()
            .unwrap_or(0)
    }

    /// Move every offset, for example with code that a later rewrite moved.
    pub fn translate(&mut self, mut map: impl FnMut(u64) -> u64) {
        for entry in &mut self.entries {
            for call in &mut entry.calls {
                for offset in call.iter_mut() {
                    *offset = map(*offset);
                }
            }
            for region in &mut entry.regions {
                for offset in region.iter_mut() {
                    *offset = map(*offset);
                }
            }
        }
    }

    /// The entries as the resume map format holds them, for `module`, the
    /// final bytes: every offset relative to its function body.
    pub fn activations(&self, module: &[u8]) -> Result<Vec<map::Activation>> {
        let bodies = body_ranges(module)?;
        let mut entries: Vec<&Entry> = self.entries.iter().collect();
        entries.sort_by_key(|entry| entry.record.ordinal);
        ensure!(
            entries
                .windows(2)
                .all(|pair| pair[0].record.ordinal < pair[1].record.ordinal),
            "duplicate on-demand activation ordinal"
        );
        entries
            .into_iter()
            .map(|entry| {
                let range = bodies
                    .get(entry.function as usize)
                    .and_then(Option::as_ref)
                    .context("resume map names a function without a body")?;
                let relative = |offset: u64| -> Result<u32> {
                    ensure!(
                        range.start <= offset && offset <= range.end,
                        "resume map offset lies outside its function body"
                    );
                    Ok(u32::try_from(offset - range.start)?)
                };
                let record = &entry.record;
                let mut flags = 0;
                if record.selector.is_some() {
                    flags |= abi::WPK_FORK_RESUME_FLAG_CATCH_SELECTOR;
                }
                if record.references.is_some() {
                    flags |= abi::WPK_FORK_RESUME_FLAG_REFERENCES;
                }
                if record.scratch.is_some() {
                    flags |= abi::WPK_FORK_RESUME_FLAG_SCRATCH;
                }
                let fields = |fields: &[ResumeField]| -> Result<Vec<map::Field>> {
                    fields.iter().map(|&field| self::field(field)).collect()
                };
                Ok(map::Activation {
                    ordinal: record.ordinal,
                    function: entry.function,
                    payload_size: record.payload_size,
                    flags,
                    scratch: record.scratch.map(|(base, offset, bytes)| map::Scratch {
                        base,
                        offset,
                        bytes,
                    }),
                    selector: record.selector.map(slot),
                    fields: fields(&record.fields)?,
                    calls: entry
                        .calls
                        .iter()
                        .map(|&[_, end]| relative(end))
                        .collect::<Result<_>>()?,
                    catch_arms: record
                        .catch_arms
                        .iter()
                        .map(|(selector, arm)| {
                            Ok(map::CatchArm {
                                selector: *selector,
                                fields: fields(arm)?,
                            })
                        })
                        .collect::<Result<_>>()?,
                    references: record.references.as_ref().map(|references| {
                        map::References {
                            vector_get: references.vector_get,
                            calls: references
                                .calls
                                .iter()
                                .map(|(slots, nulls)| map::ReferenceLanding {
                                    slots: slots.clone(),
                                    nulls: nulls.clone(),
                                })
                                .collect(),
                        }
                    }),
                })
            })
            .collect()
    }
}

fn slot(slot: ResumeSlot) -> map::Slot {
    match slot {
        ResumeSlot::Local(local) => map::Slot::Local(local),
        ResumeSlot::Scratch(offset) => map::Slot::Scratch(offset),
    }
}

fn field(field: ResumeField) -> Result<map::Field> {
    Ok(map::Field {
        slot: slot(field.slot),
        ty: match field.ty {
            ValType::I32 => fork_resume::ValType::I32,
            ValType::I64 => fork_resume::ValType::I64,
            ValType::F32 => fork_resume::ValType::F32,
            ValType::F64 => fork_resume::ValType::F64,
            ValType::V128 => fork_resume::ValType::V128,
            ValType::Ref(_) => anyhow::bail!("resume map fields are scalars"),
        },
        offset: field.offset,
    })
}

/// The module offsets of each function body (after its size prefix),
/// indexed by function index; imported functions have none.
fn body_ranges(module: &[u8]) -> Result<Vec<Option<std::ops::Range<u64>>>> {
    let mut ranges = Vec::new();
    for payload in Parser::new(0).parse_all(module) {
        match payload? {
            Payload::ImportSection(imports) => {
                for import in imports.into_imports() {
                    if matches!(
                        import?.ty,
                        wasmparser::TypeRef::Func(_) | wasmparser::TypeRef::FuncExact(_)
                    ) {
                        ranges.push(None);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let range = body.range();
                ranges.push(Some(range.start as u64..range.end as u64));
            }
            _ => {}
        }
    }
    Ok(ranges)
}

/// Where `module` holds its name section, header included, if it follows the
/// code.
fn trailing_names(module: &[u8]) -> Result<Option<std::ops::Range<usize>>> {
    let mut past_code = false;
    let mut end = 8;
    for payload in wasmparser::Parser::new(0).parse_all(module) {
        let payload = payload?;
        if let Some((id, range)) = payload.as_section() {
            if let wasmparser::Payload::CustomSection(section) = &payload {
                if past_code && section.name() == "name" {
                    return Ok(Some(end..range.end));
                }
            }
            past_code |= id == wasm_encoder::SectionId::Code as u8;
            end = range.end;
        }
    }
    Ok(None)
}

/// Refuse a map that the code generator could not hold. The program would run
/// until its first `fork` and fail there.
fn check_size(length: usize) -> Result<()> {
    let largest = abi::WPK_FORK_RESUME_MAP_MAX_BYTES;
    ensure!(
        length as u64 <= largest,
        "the program is too large to resume after fork: its map of what fork can save has \
         {length} bytes, and at most {largest} fit"
    );
    Ok(())
}

/// Narrow `artifact`'s functions table to what generated code can call and
/// append the resume header and map. Returns the result and how its code
/// moved, which module-offset metadata (the source map) must follow.
pub fn attach(
    artifact: &crate::artifact_io::MappedArtifact,
    resume: &ResumeMap,
    keep_names: bool,
    output_limit: u64,
    storage: &dyn crate::artifact_io::SpoolStorage,
) -> Result<(crate::artifact_io::MappedArtifact, fork_resume::callable::Moved)> {
    use std::io::Write;
    let activations = resume.activations(artifact.bytes())?;
    let functions = map::Functions {
        accessors: resume.accessors,
        continuations: resume.continuations,
        callable: fork_resume::callable::callable(
            artifact.bytes(),
            &resume.accessors,
            resume.continuations.as_ref(),
            &activations,
        )?,
    };
    let filled = fork_resume::callable::fill_table(artifact.bytes(), &functions.callable)?;
    let data = map::encode(&functions, &activations)?;
    check_size(data.len())?;
    let mut header = abi::WPK_FORK_RESUME_HEADER_MAGIC.to_vec();
    header.extend_from_slice(&abi::WPK_FORK_RESUME_HEADER_VERSION.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&resume.largest_payload().to_le_bytes());
    debug_assert_eq!(header.len(), abi::WPK_FORK_RESUME_HEADER_SIZE);
    let mut spool = crate::artifact_io::ArtifactSpool::with_storage(output_limit, storage)?;
    // The names follow the code, so leaving them out moves no offset the map
    // or a source map records.
    let names = (!keep_names)
        .then(|| trailing_names(&filled.bytes))
        .transpose()?
        .flatten()
        .unwrap_or(filled.bytes.len()..filled.bytes.len());
    spool.write_all(&filled.bytes[..names.start])?;
    spool.write_all(&filled.bytes[names.end..])?;
    for (name, data) in [
        (abi::WPK_FORK_RESUME_HEADER_SECTION, header),
        (abi::WPK_FORK_RESUME_MAP_SECTION, data),
    ] {
        let mut section = Vec::new();
        wasm_encoder::CustomSection {
            name: name.into(),
            data: data.into(),
        }
        .encode(&mut section);
        spool.write_all(&[0])?;
        spool.write_all(&section)?;
    }
    let attached = spool.freeze()?;
    check_landings(attached.bytes(), resume, &body_ranges(artifact.bytes())?)?;
    Ok((attached, filled.moved))
}

/// Check that the generator finds each landing of `module`, the finished
/// artifact, where the emitter put it. `bodies` are the function bodies the
/// offsets of `resume` refer to.
///
/// WHY here: the generator runs when a process forks. A frame rebuilt from the
/// wrong place would run with wrong operands, so a build that breaks the rule
/// must fail instead.
fn check_landings(
    module: &[u8],
    resume: &ResumeMap,
    bodies: &[Option<std::ops::Range<u64>>],
) -> Result<()> {
    let program = fork_resume::Program::parse(module, 1 << 16)?;
    for entry in &resume.entries {
        let start = bodies[entry.function as usize]
            .as_ref()
            .context("resume map names a function without a body")?
            .start;
        let found = program.landings(module, entry.record.ordinal)?;
        ensure!(
            entry.calls.len() == found.calls.len()
                && entry
                    .calls
                    .iter()
                    .zip(&found.calls)
                    .all(|(&[restore, _], landing)| {
                        [Some(landing.at), landing.unmarked]
                            .into_iter()
                            .flatten()
                            .any(|at| restore == start + u64::from(at))
                    })
                && found.constructs.iter().all(|&[landing, opener]| {
                    entry
                        .regions
                        .contains(&[start + u64::from(landing), start + u64::from(opener)])
                }),
            "generated resume code would restore function {} in the wrong place",
            entry.function
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_that_the_generator_cannot_hold_is_refused() {
        let largest = abi::WPK_FORK_RESUME_MAP_MAX_BYTES as usize;
        check_size(largest).unwrap();
        let error = check_size(largest + 1).unwrap_err().to_string();
        assert!(error.contains("too large to resume after fork"), "{error}");
        assert!(error.contains("117440513 bytes") && error.contains("117440512 fit"), "{error}");
    }
}
