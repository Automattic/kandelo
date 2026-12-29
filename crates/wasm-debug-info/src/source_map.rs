//! Standard source-map v3: one generated line, with absolute Wasm byte
//! offsets as columns. End markers keep synthetic instructions unmapped.
//! Inlined call stacks travel in the scopes proposal's `scopes` and
//! `ranges` (see [`crate::scopes`]).
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use anyhow::{Context, Result, ensure};

use crate::scopes::{Inlining, Stacks};
use crate::{Limits, Location};

/// A validated bounded map for exact-module callers. Source names are display
/// metadata; this type never opens or fetches them. No filename in a map binds
/// it to a module: keep it alongside the actual loaded bytes/content digest.
#[derive(Debug)]
pub struct SourceMap {
    pub files: Vec<String>,
    /// Function names and inlined call stacks the segments' contexts name.
    pub inlining: Inlining,
    segments: Vec<(u64, Option<Location>)>,
    code: Option<core::ops::Range<u64>>,
}
impl SourceMap {
    pub fn read(input: &[u8], limits: Limits) -> Result<Self> {
        ensure!(
            input.len() <= limits.section_bytes,
            "source map exceeds metadata budget"
        );
        let json: serde_json::Value = serde_json::from_slice(input)?;
        ensure!(
            json["version"] == 3 && json.get("sections").is_none(),
            "expected a flat v3 Wasm source map"
        );
        ensure!(
            json.get("sourceRoot").is_none_or(|root| root == ""),
            "source-map sourceRoot is unsupported; use complete diagnostic source paths"
        );
        let sources = json["sources"]
            .as_array()
            .context("source map has no sources")?;
        ensure!(
            sources.len() <= limits.files,
            "source map exceeds file budget"
        );
        let mut files = Vec::with_capacity(sources.len());
        let mut bytes = 0usize;
        for source in sources {
            let source = source.as_str().context("invalid source filename")?;
            ensure!(
                source.len() <= limits.path_bytes,
                "source map exceeds path budget"
            );
            bytes = bytes
                .checked_add(source.len())
                .context("source path size overflow")?;
            ensure!(
                bytes <= limits.total_path_bytes,
                "source map exceeds path budget"
            );
            files.push(source.to_owned());
        }
        let mut names = Vec::new();
        if let Some(list) = json.get("names") {
            let list = list.as_array().context("invalid source-map names")?;
            ensure!(list.len() <= limits.rows, "source map exceeds name budget");
            for name in list {
                let name = name.as_str().context("invalid source-map name")?;
                ensure!(name.len() <= limits.path_bytes, "source-map name exceeds budget");
                names.push(name.to_owned());
            }
        }
        let mappings = json["mappings"]
            .as_str()
            .context("source map has no mappings")?;
        ensure!(
            !mappings.contains(';'),
            "Wasm source map must have one generated line"
        );
        let mut segments = Vec::new();
        // Each segment's own name, for the innermost inlined frame.
        let mut segment_names = Vec::new();
        let mut values = [0i64; 5];
        for segment in mappings.split(',').filter(|segment| !segment.is_empty()) {
            ensure!(
                segments.len() < limits.rows,
                "source map exceeds row budget"
            );
            let mut reader = segment.as_bytes();
            let mut count = 0;
            while !reader.is_empty() {
                ensure!(count < values.len(), "invalid source-map segment");
                let delta = read_vlq(&mut reader)?;
                if count == 0 {
                    ensure!(delta >= 0, "unordered source-map columns");
                }
                values[count] = values[count]
                    .checked_add(delta)
                    .context("source-map delta overflow")?;
                count += 1;
            }
            ensure!(
                count == 1 || count == 4 || count == 5,
                "invalid source-map fields"
            );
            let offset = u64::try_from(values[0]).context("negative source-map offset")?;
            segment_names.push(match count {
                1 => None,
                4 => Some(None),
                _ => Some(Some(
                    usize::try_from(values[4])
                        .ok()
                        .and_then(|index| names.get(index))
                        .context("source-map name out of bounds")?
                        .clone(),
                )),
            });
            let location = if count == 1 {
                None
            } else {
                let file = u32::try_from(values[1]).context("invalid source-map file")?;
                ensure!(
                    (file as usize) < files.len(),
                    "source-map file out of bounds"
                );
                Some(Location {
                    file,
                    line: u32::try_from(values[2]).context("invalid source-map line")?,
                    column: u32::try_from(values[3]).context("invalid source-map column")?,
                    context: 0,
                })
            };
            segments.push((offset, location));
        }
        let mut inlining = Inlining::default();
        if let Some(stacks) = Stacks::read(&json, &names, files.len(), limits)? {
            let offsets: Vec<_> = segments
                .iter()
                .zip(segment_names)
                .map(|(&(offset, _), name)| (offset, name))
                .collect();
            let contexts = stacks.contexts(&offsets, &mut inlining, limits)?;
            for ((_, location), context) in segments.iter_mut().zip(contexts) {
                if let Some(location) = location {
                    location.context = context;
                }
            }
        }
        Ok(Self {
            files,
            inlining,
            segments,
            code: None,
        })
    }
    pub fn lookup(&self, offset: u64) -> Option<Location> {
        if self
            .code
            .as_ref()
            .is_some_and(|code| !code.contains(&offset))
        {
            return None;
        }
        let index = self.segments.partition_point(|(start, _)| *start <= offset);
        self.segments
            .get(index.checked_sub(1)?)
            .and_then(|(_, location)| *location)
    }
    /// Each offset where the location changes, in order, with the location
    /// from there on.
    pub fn segments(&self) -> &[(u64, Option<Location>)] {
        &self.segments
    }
    pub fn check_offsets(&mut self, code: core::ops::Range<usize>) -> Result<()> {
        for &(offset, location) in &self.segments {
            ensure!(
                offset >= code.start as u64 && offset <= code.end as u64,
                "source-map location outside Code section"
            );
            ensure!(
                offset < code.end as u64 || location.is_none(),
                "mapped location after executable code"
            );
        }
        self.code = Some(code.start as u64..code.end as u64);
        Ok(())
    }
}
const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn read_vlq(reader: &mut &[u8]) -> Result<i64> {
    let mut value = 0u64;
    for shift in (0..65).step_by(5) {
        let (&byte, rest) = reader.split_first().context("truncated source-map delta")?;
        *reader = rest;
        let digit = BASE64
            .iter()
            .position(|&candidate| candidate == byte)
            .context("invalid source-map base64")? as u64;
        ensure!(digit & 31 <= u64::MAX >> shift, "source-map delta overflow");
        value |= (digit & 31) << shift;
        if digit & 32 == 0 {
            let magnitude = i64::try_from(value >> 1).context("source-map delta overflow")?;
            return Ok(if value & 1 == 0 {
                magnitude
            } else {
                -magnitude
            });
        }
    }
    anyhow::bail!("source-map delta overflow")
}
