//! Carry an on-demand program's fork resume map through translation.
//!
//! The map (`WPK_FORK_RESUME_MAP_SECTION`) says where generated resume code
//! re-enters each activation: function indices and offsets inside each
//! body, and which functions generated code may call. Translation shifts
//! defined function indices past the kernel imports and rewrites every body,
//! so the translator records where each source instruction lands and writes
//! the map again for the output. Translated bodies also call the
//! translator's own helpers, so the callable functions, and the functions
//! table that holds them, are computed again from the output's bodies.
//!
//! The generated code's memory traffic needs no translation of its own. The
//! program's traffic goes through its memory accessors, which this
//! translator rewrites like any other source function. A copied loop also
//! polls the replica's idle word (`Rewrite::loop_stop_poll`), which is a
//! physical address already: the generated module imports the group's memory
//! and the `__vm_replica` global for it.
use anyhow::{Context, Result, ensure};
use fork_resume::Program;
use fork_resume::map::{self, ContinuationResume};
use std::borrow::Cow;
use std::collections::BTreeSet;
use wasm_encoder as enc;
use wasm_posix_program_abi::abi;
use wasmparser::{Parser, Payload};

/// What translation records for the map.
#[derive(Default)]
pub(crate) struct Carry {
    /// Per defined source function, `(source offset, output offset)` of each
    /// instruction boundary, both relative to the body after its size.
    pub(crate) boundaries: Vec<Vec<(u32, u32)>>,
}

/// The resume map, if `source` is an on-demand program.
pub(crate) fn source_map<'a>(
    source: &'a [u8],
    exports: &std::collections::BTreeMap<String, (wasmparser::ExternalKind, u32)>,
) -> Result<Option<&'a [u8]>> {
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
    // The output gets a map of the newest version, which only a source that
    // has one declares (`program_extensions::resume_map_v1`).
    ensure!(
        data.get(4..6) == Some(&abi::WPK_FORK_RESUME_MAP_VERSION.to_le_bytes()),
        "fork instrumentation wrote an older resume map; instrument the program again"
    );
    let Some(&(wasmparser::ExternalKind::Table, _)) =
        exports.get(abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT)
    else {
        anyhow::bail!(
            "on-demand program does not export {}",
            abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT
        );
    };
    Ok(Some(data))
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
    let named = map::decode_each(source_map, |activation, _, _| {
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
        for end in &mut activation.calls {
            *end = moved(*end)?;
        }
        let length = *bodies.get(k).context("output lost a source body")?;
        ensure!(
            boundaries.last().map(|&(_, to)| to) == Some(length),
            "output body {k} does not match its translation"
        );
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
    let accessors = named.accessors.map(&function);
    let continuations = named.continuations.map(|named| map::Continuations {
        dispatcher: named.dispatcher.map(|dispatcher| map::Dispatcher {
            enter: function(dispatcher.enter),
            run: function(dispatcher.run),
        }),
        resume: match named.resume {
            ContinuationResume::Stack { suspend } => ContinuationResume::Stack {
                suspend: function(suspend),
            },
            ContinuationResume::Frame { restored, leave, unwind } => ContinuationResume::Frame {
                restored: function(restored),
                leave: function(leave),
                unwind,
            },
        },
        ..named
    });
    let functions = map::Functions {
        accessors,
        continuations,
        callable: fork_resume::callable::callable(
            output,
            &accessors,
            continuations.as_ref(),
            &activations,
        )?,
    };
    // The output has no module-offset metadata, so how the code moved does
    // not matter here.
    let filled = fork_resume::callable::fill_table(output, &functions.callable)?;
    let output = filled.bytes.as_slice();
    let data = map::encode(&functions, &activations)?;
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

/// Check that the generator restores each operand stack of the translated
/// `output` where it does in `source`. Generated code would otherwise run with
/// wrong operands when a process forks.
pub(crate) fn check_landings(
    source: &[u8],
    output: &[u8],
    imported_functions: u32,
    carry: &Carry,
) -> Result<()> {
    let before = Program::parse(source, 1 << 16).context("indexing the source program")?;
    let after = Program::parse(output, 1 << 16).context("indexing the translated program")?;
    let ordinals: BTreeSet<u32> = before.sites().map(|site| site.ordinal).collect();
    for ordinal in ordinals {
        let function = before.function_of(ordinal)?;
        let boundaries = &carry.boundaries[(function - imported_functions) as usize];
        let moved = |offset: u32| {
            let at = boundaries.binary_search_by_key(&offset, |&(from, _)| from);
            at.ok().map(|at| boundaries[at].1)
        };
        let source = before.landings(source, ordinal)?;
        let output = after.landings(output, ordinal)?;
        ensure!(
            source.calls.iter().map(|call| moved(call.at)).eq(output.calls.iter().map(|call| Some(call.at)))
                && source
                    .constructs
                    .iter()
                    .map(|&[landing, opener]| moved(landing).zip(moved(opener)))
                    .eq(output.constructs.iter().map(|&[landing, opener]| Some((landing, opener)))),
            "generated resume code would restore source function {function} in the wrong place"
        );
    }
    Ok(())
}

/// The length of each body, after its size.
fn code_bodies(module: &[u8]) -> Result<Vec<u32>> {
    let mut bodies = Vec::new();
    for payload in Parser::new(0).parse_all(module) {
        if let Payload::CodeSectionEntry(body) = payload? {
            bodies.push(u32::try_from(body.range().len())?);
        }
    }
    Ok(bodies)
}
