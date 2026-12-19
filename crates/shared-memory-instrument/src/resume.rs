//! Carry an on-demand program's fork resume map through translation.
//!
//! The map (`WPK_FORK_RESUME_MAP_SECTION`) says where generated resume code
//! re-enters each activation: function indices, where each body lies in the
//! Code section and offsets inside each body. Translation shifts defined
//! function indices past the growth import and rewrites every body, so the
//! translator records where each source instruction lands and writes the
//! map again for the output. The generated code's memory traffic needs no
//! translation of its own: it goes through the program's memory accessors,
//! which this translator rewrites like any other source function.
use anyhow::{Context, Result, ensure};
use fork_resume::map;
use std::borrow::Cow;
use wasm_encoder as enc;
use wasm_posix_program_abi::abi;
use wasmparser::{Parser, Payload};

/// What translation records for the map.
#[derive(Default)]
pub(crate) struct Carry {
    /// Index of the exported funcref table of every function, which the
    /// output fills with every output function.
    pub(crate) table: u32,
    /// Per defined source function, `(source offset, output offset)` of each
    /// instruction boundary, both relative to the body after its size.
    pub(crate) boundaries: Vec<Vec<(u32, u32)>>,
}

/// The resume map and the index of the functions table, if `source` is an
/// on-demand program.
pub(crate) fn source_map<'a>(
    source: &'a [u8],
    exports: &std::collections::BTreeMap<String, (wasmparser::ExternalKind, u32)>,
) -> Result<Option<(&'a [u8], u32)>> {
    let mut found = None;
    for payload in Parser::new(0).parse_all(source) {
        if let Payload::CustomSection(section) = payload? {
            if section.name() == abi::WPK_FORK_RESUME_MAP_SECTION {
                ensure!(found.is_none(), "duplicate fork resume map");
                found = Some(section.data());
            }
        }
    }
    let Some(data) = found else {
        return Ok(None);
    };
    let Some(&(wasmparser::ExternalKind::Table, table)) =
        exports.get(abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT)
    else {
        anyhow::bail!(
            "on-demand program does not export {}",
            abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT
        );
    };
    Ok(Some((data, table)))
}

/// `output` with the source map rewritten for it. `function` maps a source
/// function index to its output index; defined source function `k` is body
/// `k` of the output.
pub(crate) fn attach(
    output: &[u8],
    source_map: &[u8],
    imported_functions: u32,
    carry: &Carry,
    function: impl Fn(u32) -> u32,
) -> Result<Vec<u8>> {
    let mut activations = Vec::new();
    let accessors = map::decode_each(source_map, |activation, _, _| {
        activations.push(activation);
        Ok(())
    })
    .context("reading the source's fork resume map")?;
    let bodies = code_bodies(output)?;
    for activation in &mut activations {
        let k = activation
            .function
            .checked_sub(imported_functions)
            .context("fork resume map names an imported function")? as usize;
        let boundaries = carry
            .boundaries
            .get(k)
            .context("fork resume map names a function without a body")?;
        let moved = |offset: u32| -> Result<u32> {
            boundaries
                .binary_search_by_key(&offset, |&(from, _)| from)
                .map(|at| boundaries[at].1)
                .ok()
                .context("fork resume map offset is not an instruction boundary")
        };
        for call in &mut activation.calls {
            for offset in call.iter_mut() {
                *offset = moved(*offset)?;
            }
        }
        for region in &mut activation.regions {
            for offset in region.iter_mut() {
                *offset = moved(*offset)?;
            }
        }
        let body = *bodies.get(k).context("output lost a source body")?;
        ensure!(
            boundaries.last().map(|&(_, to)| to) == Some(body[1]),
            "output body {k} does not match its translation"
        );
        activation.body = body;
        activation.function = function(activation.function);
        if let Some(references) = &mut activation.references {
            references.vector_get = function(references.vector_get);
            for landing in &mut references.calls {
                for (_, decoder) in &mut landing.slots {
                    *decoder = function(*decoder);
                }
            }
        }
    }
    let data = map::encode(&accessors.map(&function), &activations)?;
    let mut module = enc::Module::new();
    for payload in Parser::new(0).parse_all(output) {
        let payload = payload?;
        if let Payload::CustomSection(section) = &payload {
            ensure!(
                section.name() != abi::WPK_FORK_RESUME_MAP_SECTION,
                "translation kept the source's fork resume map"
            );
        }
        if let Some((id, range)) = payload.as_section() {
            module.section(&enc::RawSection {
                id,
                data: &output[range],
            });
        }
    }
    module.section(&enc::CustomSection {
        name: Cow::Borrowed(abi::WPK_FORK_RESUME_MAP_SECTION),
        data: Cow::Owned(data),
    });
    Ok(module.finish())
}

/// Where each body lies in the Code section's contents, after its size.
fn code_bodies(module: &[u8]) -> Result<Vec<[u32; 2]>> {
    let mut start = None;
    let mut bodies = Vec::new();
    for payload in Parser::new(0).parse_all(module) {
        match payload? {
            Payload::CodeSectionStart { range, .. } => start = Some(range.start),
            Payload::CodeSectionEntry(body) => {
                let range = body.range();
                let at = range.start - start.context("body before the Code section")?;
                bodies.push([u32::try_from(at)?, u32::try_from(range.len())?]);
            }
            _ => {}
        }
    }
    Ok(bodies)
}
