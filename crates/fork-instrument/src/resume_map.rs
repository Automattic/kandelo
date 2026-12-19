//! The resume map of an on-demand fork artifact: where generated resume code
//! re-enters each activation. The format is declared next to
//! `WPK_FORK_RESUME_MAP_SECTION` in `wasm-posix-program-abi`; the design is in
//! `docs/plans/2026-12-18-on-demand-fork-resume-design.md`.
//!
//! Emission records offsets relative to each emitted body. [`Recorder`] makes
//! them Code-section relative as the bodies are placed, [`ResumeMap`] turns
//! them into module offsets so later rewrites that move code (the
//! shadow-stack guard) can translate them, and [`ResumeMap::encode`] writes
//! them relative to the bodies of the final module, with where each body
//! lies in its Code section.
use crate::streaming::{ActivationResumeRecord, ResumeField, ResumeSlot};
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
    /// `[restore_start, call_start, call_end]` per call ordinal.
    pub calls: Vec<[u64; 3]>,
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
                let [restore, start, end] = call.context("unrecorded on-demand call")?;
                Ok([at(restore)?, at(start)?, at(end)?])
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
    pub fn finish(
        self,
        module: &[u8],
        accessors: Option<[u32; abi::WPK_FORK_RESUME_MAP_ACCESSORS]>,
    ) -> Result<Option<ResumeMap>> {
        ensure!(self.pending.is_none(), "unplaced resume record");
        if self.entries.is_empty() {
            return Ok(None);
        }
        let base = crate::debug_info::code_offset(module)?;
        let mut map = ResumeMap {
            accessors: accessors.context("on-demand output has no memory accessors")?,
            entries: self.entries,
        };
        map.translate(|offset| base + offset);
        Ok(Some(map))
    }
}

/// Every on-demand activation of one module, with module offsets.
#[derive(Clone, Debug)]
pub struct ResumeMap {
    /// Final function indices of the memory accessors, in header order.
    pub accessors: [u32; abi::WPK_FORK_RESUME_MAP_ACCESSORS],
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

    /// Encode the section for `module`, the final bytes, writing every
    /// offset relative to its function body.
    pub fn encode(&self, module: &[u8]) -> Result<Vec<u8>> {
        let (code_start, bodies) = body_ranges(module)?;
        let mut entries: Vec<&Entry> = self.entries.iter().collect();
        entries.sort_by_key(|entry| entry.record.ordinal);
        ensure!(
            entries
                .windows(2)
                .all(|pair| pair[0].record.ordinal < pair[1].record.ordinal),
            "duplicate on-demand activation ordinal"
        );
        let mut out = Vec::new();
        out.extend_from_slice(&abi::WPK_FORK_RESUME_MAP_MAGIC);
        out.extend_from_slice(&abi::WPK_FORK_RESUME_MAP_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        for accessor in self.accessors {
            accessor.encode(&mut out);
        }
        let count = |n: usize| u32::try_from(n).context("resume map count overflow");
        count(entries.len())?.encode(&mut out);
        let mut next_ordinal = 0;
        for entry in entries {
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
            (record.ordinal - next_ordinal).encode(&mut out);
            next_ordinal = record.ordinal + 1;
            entry.function.encode(&mut out);
            u32::try_from(range.start - code_start)?.encode(&mut out);
            u32::try_from(range.end - range.start)?.encode(&mut out);
            record.payload_size.encode(&mut out);
            flags.encode(&mut out);
            if let Some((base, offset, bytes)) = record.scratch {
                base.encode(&mut out);
                offset.encode(&mut out);
                bytes.encode(&mut out);
            }
            count(record.fields.len())?.encode(&mut out);
            count(entry.calls.len())?.encode(&mut out);
            count(entry.regions.len())?.encode(&mut out);
            count(record.catch_arms.len())?.encode(&mut out);
            if let Some(slot) = record.selector {
                encode_field(
                    &mut out,
                    ResumeField {
                        slot,
                        ty: ValType::I32,
                        offset: 8,
                    },
                )?;
            }
            if let Some(references) = &record.references {
                ensure!(
                    references.calls.len() == entry.calls.len(),
                    "reference landings do not match the calls"
                );
                references.vector_get.encode(&mut out);
            }
            for &field in &record.fields {
                encode_field(&mut out, field)?;
            }
            for &[restore, start, end] in &entry.calls {
                let [restore, start, end] = [relative(restore)?, relative(start)?, relative(end)?];
                ensure!(
                    restore <= start && start < end,
                    "resume map call offsets are out of order"
                );
                restore.encode(&mut out);
                (start - restore).encode(&mut out);
                (end - start).encode(&mut out);
            }
            for &[restore, enter] in &entry.regions {
                let [restore, enter] = [relative(restore)?, relative(enter)?];
                ensure!(
                    restore <= enter,
                    "resume map region offsets are out of order"
                );
                restore.encode(&mut out);
                (enter - restore).encode(&mut out);
            }
            for (slots, nulls) in record.references.iter().flat_map(|r| &r.calls) {
                count(slots.len())?.encode(&mut out);
                count(nulls.len())?.encode(&mut out);
                for &(local, decoder) in slots {
                    local.encode(&mut out);
                    decoder.encode(&mut out);
                }
                for &local in nulls {
                    local.encode(&mut out);
                }
            }
            for (selector, fields) in &record.catch_arms {
                selector.encode(&mut out);
                count(fields.len())?.encode(&mut out);
                for &field in fields {
                    encode_field(&mut out, field)?;
                }
            }
        }
        Ok(out)
    }
}

fn encode_field(out: &mut Vec<u8>, field: ResumeField) -> Result<()> {
    let (slot, kind) = match field.slot {
        ResumeSlot::Local(local) => (local, abi::WPK_FORK_RESUME_SLOT_LOCAL),
        ResumeSlot::Scratch(offset) => (offset, abi::WPK_FORK_RESUME_SLOT_SCRATCH),
    };
    slot.encode(out);
    out.push(value_type_byte(field.ty)?);
    out.push(kind);
    field.offset.encode(out);
    Ok(())
}

fn value_type_byte(ty: ValType) -> Result<u8> {
    Ok(match ty {
        ValType::I32 => 0x7f,
        ValType::I64 => 0x7e,
        ValType::F32 => 0x7d,
        ValType::F64 => 0x7c,
        ValType::V128 => 0x7b,
        ValType::Ref(_) => anyhow::bail!("resume map fields are scalars"),
    })
}

/// Where the Code section's contents start, and the module offsets of each
/// function body (after its size prefix), indexed by function index;
/// imported functions have none.
fn body_ranges(module: &[u8]) -> Result<(u64, Vec<Option<std::ops::Range<u64>>>)> {
    let mut code_start = None;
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
            Payload::CodeSectionStart { range, .. } => code_start = Some(range.start as u64),
            Payload::CodeSectionEntry(body) => {
                let range = body.range();
                ranges.push(Some(range.start as u64..range.end as u64));
            }
            _ => {}
        }
    }
    Ok((code_start.context("module has no Code section")?, ranges))
}

/// Append the encoded map as a custom section of `artifact`.
pub fn attach(
    artifact: &crate::artifact_io::MappedArtifact,
    map: &ResumeMap,
    output_limit: u64,
) -> Result<crate::artifact_io::MappedArtifact> {
    use std::io::Write;
    let data = map.encode(artifact.bytes())?;
    let mut header = abi::WPK_FORK_RESUME_HEADER_MAGIC.to_vec();
    header.extend_from_slice(&abi::WPK_FORK_RESUME_HEADER_VERSION.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&map.largest_payload().to_le_bytes());
    debug_assert_eq!(header.len(), abi::WPK_FORK_RESUME_HEADER_SIZE);
    let mut spool = crate::artifact_io::ArtifactSpool::new(output_limit)?;
    spool.write_all(artifact.bytes())?;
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
    spool.freeze()
}
