//! Standard source-map v3: one generated line, with absolute Wasm byte
//! offsets as columns. End markers keep synthetic instructions unmapped.
//! Inlined call stacks travel in the scopes proposal's `scopes` and
//! `ranges` (see [`super::scopes`]).
use super::LineTable;
use super::scopes::RangeWriter;
use crate::artifact_io::{ArtifactSpool, MappedArtifact};
use anyhow::{Context, Result, ensure};
use std::io::Write;
use std::sync::Arc;
use wasm_debug_info::{Inlining, Location, SourceMap};

pub(crate) struct Recorder {
    maximum_rows: usize,
    rows: usize,
    body: Vec<[u64; 3]>,
    spool: ArtifactSpool,
    lines: Arc<LineTable>,
}
impl Recorder {
    pub fn new(maximum_rows: usize, lines: Arc<LineTable>) -> Result<Self> {
        Ok(Self {
            maximum_rows,
            rows: 0,
            body: Vec::new(),
            lines,
            spool: ArtifactSpool::new(
                u64::try_from(maximum_rows)?
                    .checked_mul(24)
                    .context("debug record budget overflow")?,
            )?,
        })
    }
    pub fn reset(&mut self) -> Result<()> {
        *self = Self::new(self.maximum_rows, self.lines.clone())?;
        Ok(())
    }
    pub fn record(&mut self, source: usize, start: usize, end: usize) -> Result<()> {
        ensure!(start <= end, "reversed source instruction span");
        if start == end {
            return Ok(());
        }
        let Some(location) = self.lines.lookup(source as u64) else {
            return Ok(());
        };
        if let Some(previous) = self.body.last_mut() {
            ensure!(
                previous[1] <= start as u64,
                "overlapping emitted source spans"
            );
            if previous[1] == start as u64 && self.lines.lookup(previous[2]) == Some(location) {
                previous[1] = end as u64;
                return Ok(());
            }
        }
        ensure!(
            self.rows < self.maximum_rows,
            "emitted debug locations exceed row budget"
        );
        ensure!(
            self.body.last().is_none_or(|row| row[1] <= start as u64),
            "overlapping emitted source spans"
        );
        self.rows += 1;
        self.body.push([start as u64, end as u64, source as u64]);
        Ok(())
    }
    /// Called after the body's actual LEB length prefix is written to the
    /// Code spool. Local offsets include the encoded local declarations.
    pub fn place_function(&mut self, code_relative_body_start: u64) -> Result<()> {
        for [start, end, source] in self.body.drain(..) {
            for value in [
                code_relative_body_start
                    .checked_add(start)
                    .context("debug offset overflow")?,
                code_relative_body_start
                    .checked_add(end)
                    .context("debug offset overflow")?,
                source,
            ] {
                self.spool.write_all(&value.to_le_bytes())?;
            }
        }
        Ok(())
    }
    pub fn finish(self, module: &[u8], limit: u64) -> Result<MappedArtifact> {
        ensure!(self.body.is_empty(), "unplaced debug function");
        let records = self.spool.freeze()?;
        let base = super::code_offset(module)?;
        let mut writer = Writer::new(&self.lines.files, &self.lines.inlining, limit)?;
        for record in records.bytes().chunks_exact(24) {
            let value = |offset| u64::from_le_bytes(record[offset..offset + 8].try_into().unwrap());
            if let Some(location) = self.lines.lookup(value(16)) {
                writer.range(base + value(0), base + value(8), location)?;
            }
        }
        writer.finish()
    }
}

pub(super) struct Writer<'a> {
    spool: ArtifactSpool,
    last_column: u64,
    last_location: [i64; 4],
    pending_end: Option<u64>,
    first: bool,
    inlining: &'a Inlining,
    ranges: RangeWriter,
}
impl<'a> Writer<'a> {
    pub fn new(files: &[String], inlining: &'a Inlining, limit: u64) -> Result<Self> {
        let mut spool = ArtifactSpool::new(limit)?;
        spool.write_all(b"{\"version\":3,\"sources\":")?;
        serde_json::to_writer(&mut spool, files)?;
        spool.write_all(b",\"names\":")?;
        serde_json::to_writer(&mut spool, &inlining.names)?;
        spool.write_all(b",\"mappings\":\"")?;
        Ok(Self {
            spool,
            last_column: 0,
            last_location: [0; 4],
            pending_end: None,
            first: true,
            inlining,
            ranges: RangeWriter::new(files.len(), limit),
        })
    }
    fn segment(&mut self, column: u64, location: Option<Location>) -> Result<()> {
        ensure!(column >= self.last_column, "unordered source-map locations");
        if !self.first {
            self.spool.write_all(b",")?;
        }
        self.first = false;
        vlq(&mut self.spool, i64::try_from(column - self.last_column)?)?;
        self.last_column = column;
        if let Some(location) = location {
            let values = [
                i64::from(location.file),
                i64::from(location.line),
                i64::from(location.column),
            ];
            for (value, previous) in values.into_iter().zip(&mut self.last_location) {
                vlq(&mut self.spool, value - *previous)?;
                *previous = value;
            }
            // The innermost inlined function names the segment.
            let name = self
                .inlining
                .contexts
                .get(location.context as usize)
                .context("source location names an unknown inlined call stack")?
                .name;
            if let Some(name) = name {
                vlq(&mut self.spool, i64::from(name) - self.last_location[3])?;
                self.last_location[3] = i64::from(name);
            }
        }
        self.ranges.segment(self.inlining, column, location)
    }
    pub fn range(&mut self, start: u64, end: u64, location: Location) -> Result<()> {
        ensure!(start < end, "empty source-map span");
        if let Some(previous) = self.pending_end {
            ensure!(start >= previous, "overlapping source-map spans");
            if previous < start {
                self.segment(previous, None)?;
            }
        }
        self.segment(start, Some(location))?;
        self.pending_end = Some(end);
        Ok(())
    }
    pub fn finish(mut self) -> Result<MappedArtifact> {
        if let Some(end) = self.pending_end {
            self.segment(end, None)?;
        }
        self.spool.write_all(b"\"")?;
        if let Some(members) = self.ranges.finish(self.last_column)? {
            self.spool.write_all(members.as_bytes())?;
        }
        self.spool.write_all(b"}")?;
        self.spool.freeze()
    }
}
const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
fn vlq(output: &mut impl Write, value: i64) -> Result<()> {
    let mut unsigned = value
        .unsigned_abs()
        .checked_mul(2)
        .context("source-map delta overflow")?
        | u64::from(value < 0);
    loop {
        let mut digit = (unsigned & 31) as usize;
        unsigned >>= 5;
        if unsigned != 0 {
            digit |= 32;
        }
        output.write_all(&[BASE64[digit]])?;
        if unsigned == 0 {
            return Ok(());
        }
    }
}

/// Write a map again.
pub trait Rewrite {
    /// Canonicalize the fields we actually use. Optimizer temporary paths in
    /// `file`, source contents and optional names do not become module identity.
    fn encode(&self, limit: u64) -> Result<MappedArtifact>;
    /// Re-encode this map for code another pass moved. `translate` maps each
    /// offset in the old module to the new one and must never move a later
    /// offset before an earlier one. Two locations that land on the same
    /// offset keep the later one.
    fn translate(&self, translate: impl Fn(u64) -> u64, limit: u64) -> Result<MappedArtifact>;
}

impl Rewrite for SourceMap {
    fn encode(&self, limit: u64) -> Result<MappedArtifact> {
        let mut writer = Writer::new(&self.files, &self.inlining, limit)?;
        for &(offset, location) in self.segments() {
            writer.segment(offset, location)?;
        }
        writer.finish()
    }
    fn translate(&self, translate: impl Fn(u64) -> u64, limit: u64) -> Result<MappedArtifact> {
        let mut segments: Vec<(u64, Option<Location>)> = Vec::with_capacity(self.segments().len());
        for &(offset, location) in self.segments() {
            let offset = translate(offset);
            if let Some(&(last, _)) = segments.last() {
                ensure!(offset >= last, "translation reordered source-map locations");
                if offset == last {
                    segments.pop();
                }
            }
            segments.push((offset, location));
        }
        let mut writer = Writer::new(&self.files, &self.inlining, limit)?;
        for (offset, location) in segments {
            writer.segment(offset, location)?;
        }
        writer.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recorder_budget_counts_useful_ranges_and_preserves_unmapped_gaps() {
        let lines = Arc::new(LineTable {
            files: vec!["user.rs".into()],
            inlining: Default::default(),
            spans: vec![super::super::Span {
                start: 10,
                end: 30,
                location: Some(Location {
                    file: 0,
                    line: 1,
                    column: 2,
                    context: 0,
                }),
            }],
        });
        let mut recorder = Recorder::new(1, lines).unwrap();
        for position in 0..100_000 {
            recorder.record(0, position, position + 1).unwrap();
        }
        assert_eq!(recorder.rows, 0);
        for position in 0..100 {
            recorder.record(10, position, position + 1).unwrap();
        }
        assert_eq!(recorder.body, vec![[0, 100, 10]]);
        recorder.record(0, 100, 101).unwrap();
        assert!(
            recorder
                .record(10, 101, 102)
                .unwrap_err()
                .to_string()
                .contains("row budget")
        );
        // Resetting for a retried emission keeps the same bounded line table.
        recorder.reset().unwrap();
        recorder.record(10, 0, 1).unwrap();
        assert_eq!(recorder.rows, 1);
    }
    #[test]
    fn range_ends_leave_gaps_and_helpers_unmapped() {
        let location = Location {
            file: 0,
            line: 15,
            column: 7,
            context: 0,
        };
        let inlining = Default::default();
        let mut writer = Writer::new(&["source.rs".into()], &inlining, 4096).unwrap();
        writer.range(100, 102, location).unwrap();
        writer
            .range(
                105,
                107,
                Location {
                    line: 3,
                    ..location
                },
            )
            .unwrap();
        let bytes = writer.finish().unwrap();
        let map = SourceMap::read(bytes.bytes(), Default::default()).unwrap();
        assert_eq!(map.lookup(99), None);
        assert_eq!(map.lookup(100), Some(location));
        assert_eq!(map.lookup(102), None);
        assert_eq!(map.lookup(104), None);
        assert_eq!(map.lookup(105).unwrap().line, 3);
        assert_eq!(map.lookup(107), None);
        assert_eq!(map.lookup(1000), None);
    }

    #[test]
    fn malformed_and_oversized_maps_fail_explicitly() {
        for mappings in [
            "g",
            "!",
            "AA",
            "AAAAAA",
            "DAAA",
            "ACAA",
            "AADA",
            "AAAD",
            "/////////////f",
        ] {
            let json = serde_json::json!({"version":3,"sources":["test.rs"],"mappings":mappings});
            assert!(
                SourceMap::read(json.to_string().as_bytes(), Default::default()).is_err(),
                "{mappings}"
            );
        }
        let input = br#"{"version":3,"sources":["test.rs"],"mappings":"AAAA,C"}"#;
        let mut limits = super::super::Limits::default();
        limits.rows = 1;
        assert!(
            SourceMap::read(input, limits)
                .unwrap_err()
                .to_string()
                .contains("row budget")
        );
        limits.rows = 100;
        limits.files = 0;
        assert!(
            SourceMap::read(input, limits)
                .unwrap_err()
                .to_string()
                .contains("file budget")
        );
    }

    #[test]
    fn translation_moves_ranges_and_keeps_the_later_of_two_collapsed_locations() {
        let location = Location {
            file: 0,
            line: 4,
            column: 2,
            context: 0,
        };
        let inlining = Default::default();
        let mut writer = Writer::new(&["source.rs".into()], &inlining, 4096).unwrap();
        writer.range(100, 102, location).unwrap();
        writer.range(102, 104, Location { line: 9, ..location }).unwrap();
        let map = SourceMap::read(writer.finish().unwrap().bytes(), Default::default()).unwrap();
        // 20 bytes inserted at 102; the first range then collapses onto 101.
        let moved = map
            .translate(|offset| if offset >= 102 { offset + 20 } else { offset }, 4096)
            .unwrap();
        let moved = SourceMap::read(moved.bytes(), Default::default()).unwrap();
        assert_eq!(moved.lookup(100), Some(location));
        assert_eq!(moved.lookup(121).unwrap().line, 4);
        assert_eq!(moved.lookup(122).unwrap().line, 9);
        assert_eq!(moved.lookup(124), None);
        let collapsed = map.translate(|offset| offset.max(102), 4096).unwrap();
        let collapsed = SourceMap::read(collapsed.bytes(), Default::default()).unwrap();
        assert_eq!(collapsed.lookup(102).unwrap().line, 9);
        let Err(error) = map.translate(|offset| 200 - offset, 4096) else {
            panic!("a translation that reorders locations must fail");
        };
        assert!(error.to_string().contains("reordered"), "{error}");
    }

    #[test]
    fn a_map_without_a_final_marker_cannot_resolve_past_its_module() {
        let mut map = SourceMap::read(
            br#"{"version":3,"sources":["test.rs"],"mappings":"UAAA"}"#,
            Default::default(),
        )
        .unwrap();
        map.check_offsets(10..20).unwrap();
        assert!(map.lookup(19).is_some());
        assert_eq!(map.lookup(20), None);
        assert_eq!(map.lookup(u64::MAX), None);
    }
}
