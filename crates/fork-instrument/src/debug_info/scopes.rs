//! Inlined call stacks in a source map, as the ECMA-426 scopes proposal
//! encodes them (`scopes` and `ranges`, the 2026-11-10 shape Binaryen 134
//! reads and writes).
//!
//! A [`Location`] whose `context` is not 0 lies in inlined code. Its context
//! names the inlined function and every caller between it and the function
//! the code belongs to, each with the place it called the next one. In the
//! map, each frame is a generated range whose definition is a placeholder
//! original scope carrying the function's name, and each inlined frame's
//! range records its call site. The mapping itself keeps the innermost
//! position. This is the subset of the proposal Binaryen keeps: it rebuilds
//! ranges from per-instruction stacks, and its output scopes are likewise
//! zero-width name carriers, so scope extents, kinds, variables and bindings
//! are neither written nor read.
use super::Location;
use anyhow::{Context as _, Result, bail, ensure};
use std::collections::HashMap;

/// A function on an inlined call stack and the position reached in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    /// Index into [`Inlining::names`].
    pub name: Option<u32>,
    /// Where this function called the next frame. Its context is 0.
    pub location: Location,
}

/// An inlined call stack, without the innermost position, which a mapping
/// gives.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Context {
    /// Callers, outermost first.
    pub callers: Vec<Frame>,
    /// The innermost, inlined function.
    pub name: Option<u32>,
}

/// Function names and inlined call stacks for one map or line table.
/// Context 0 is the empty stack: code that was not inlined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inlining {
    pub names: Vec<String>,
    pub contexts: Vec<Context>,
    name_ids: HashMap<String, u32>,
    context_ids: HashMap<Context, u32>,
    name_bytes: usize,
}

impl Default for Inlining {
    fn default() -> Self {
        Self {
            names: Vec::new(),
            contexts: vec![Context::default()],
            name_ids: HashMap::new(),
            context_ids: HashMap::from([(Context::default(), 0)]),
            name_bytes: 0,
        }
    }
}

impl Inlining {
    pub fn is_empty(&self) -> bool {
        self.contexts.len() == 1
    }

    pub fn name(&mut self, name: &str, limits: super::Limits) -> Result<u32> {
        if let Some(&id) = self.name_ids.get(name) {
            return Ok(id);
        }
        ensure!(
            name.len() <= limits.path_bytes,
            "debug function name exceeds budget"
        );
        self.name_bytes = self
            .name_bytes
            .checked_add(name.len())
            .context("debug function name size overflow")?;
        ensure!(
            self.name_bytes <= limits.section_bytes && self.names.len() < limits.rows,
            "debug function names exceed budget"
        );
        let id = u32::try_from(self.names.len())?;
        self.names.push(name.to_owned());
        self.name_ids.insert(name.to_owned(), id);
        Ok(id)
    }

    /// The id of `context`; an empty caller list is context 0.
    pub fn context(&mut self, context: Context, limits: super::Limits) -> Result<u32> {
        if context.callers.is_empty() {
            return Ok(0);
        }
        if let Some(&id) = self.context_ids.get(&context) {
            return Ok(id);
        }
        ensure!(
            self.contexts.len() < limits.rows,
            "inlined call stacks exceed debug row budget"
        );
        let id = u32::try_from(self.contexts.len())?;
        self.contexts.push(context.clone());
        self.context_ids.insert(context, id);
        Ok(id)
    }

    /// The frames at `location`, outermost first; the last is `location`
    /// itself in the innermost function. Empty for context 0 beyond that one
    /// frame, whose function the caller names (from the module's name
    /// section).
    pub fn frames(&self, location: Location) -> Vec<Frame> {
        let context = self
            .contexts
            .get(location.context as usize)
            .cloned()
            .unwrap_or_default();
        let mut frames = context.callers;
        frames.push(Frame {
            name: context.name,
            location: Location { context: 0, ..location },
        });
        frames
    }
}

/// One generated range: a frame's function (definition) and, for an inlined
/// frame, where its caller called it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    /// `(source, scope)` of the placeholder scope naming the function.
    definition: (u32, u32),
    call_site: Option<Location>,
}

/// Writes `scopes` and `ranges` alongside a mappings stream.
pub(super) struct RangeWriter {
    files: usize,
    /// Placeholder scopes per source: the function name each one carries.
    scopes: Vec<Vec<Option<u32>>>,
    scope_ids: HashMap<(u32, Option<u32>), u32>,
    open: Vec<Range>,
    ranges: Vec<u8>,
    column: u64,
    definition: (i64, i64),
    limit: u64,
}

impl RangeWriter {
    pub fn new(files: usize, limit: u64) -> Self {
        Self {
            files,
            scopes: vec![Vec::new(); files],
            scope_ids: HashMap::new(),
            open: Vec::new(),
            ranges: Vec::new(),
            column: 0,
            definition: (0, 0),
            limit,
        }
    }

    fn scope(&mut self, file: u32, name: Option<u32>) -> Result<u32> {
        ensure!((file as usize) < self.files, "inlined frame file out of bounds");
        if let Some(&id) = self.scope_ids.get(&(file, name)) {
            return Ok(id);
        }
        let scopes = &mut self.scopes[file as usize];
        let id = u32::try_from(scopes.len())?;
        scopes.push(name);
        self.scope_ids.insert((file, name), id);
        Ok(id)
    }

    /// The generated ranges for the stack at `location`: one per frame, the
    /// outermost first, or none when the code was not inlined.
    fn stack(&mut self, inlining: &Inlining, location: Option<Location>) -> Result<Vec<Range>> {
        let Some(location) = location.filter(|location| location.context != 0) else {
            return Ok(Vec::new());
        };
        let frames = inlining.frames(location);
        let mut ranges = Vec::with_capacity(frames.len());
        for (index, frame) in frames.iter().enumerate() {
            ranges.push(Range {
                definition: (frame.location.file, self.scope(frame.location.file, frame.name)?),
                call_site: index.checked_sub(1).map(|caller| frames[caller].location),
            });
        }
        Ok(ranges)
    }

    /// Called for each mapping segment, in order.
    pub fn segment(&mut self, inlining: &Inlining, column: u64, location: Option<Location>) -> Result<()> {
        let stack = self.stack(inlining, location)?;
        let kept = self
            .open
            .iter()
            .zip(&stack)
            .take_while(|(open, wanted)| open == wanted)
            .count();
        while self.open.len() > kept {
            self.open.pop();
            self.item(b'F', &[])?;
            self.position(column)?;
        }
        for (depth, range) in stack.into_iter().enumerate().skip(kept) {
            // Flags: a definition, and for the outermost range a generated
            // function (`[[StackFrameType]]` original).
            let flags = 0x2 | if depth == 0 { 0x4 } else { 0 };
            self.item(b'E', &[])?;
            unsigned(&mut self.ranges, flags)?;
            self.position(column)?;
            let (source, scope) = (i64::from(range.definition.0), i64::from(range.definition.1));
            let delta = source - self.definition.0;
            signed(&mut self.ranges, delta)?;
            if delta == 0 {
                signed(&mut self.ranges, scope - self.definition.1)?;
            } else {
                unsigned(&mut self.ranges, scope as u64)?;
            }
            self.definition = (source, scope);
            if let Some(site) = range.call_site {
                self.item(b'I', &[u64::from(site.file), u64::from(site.line), u64::from(site.column)])?;
            }
            self.open.push(range);
        }
        ensure!(
            self.ranges.len() as u64 <= self.limit,
            "inlined call stacks exceed source-map budget"
        );
        Ok(())
    }

    fn item(&mut self, tag: u8, values: &[u64]) -> Result<()> {
        if !self.ranges.is_empty() {
            self.ranges.push(b',');
        }
        unsigned(&mut self.ranges, u64::from(tag - b'A'))?;
        for &value in values {
            unsigned(&mut self.ranges, value)?;
        }
        Ok(())
    }

    /// A range position: on generated line 0, a column delta.
    fn position(&mut self, column: u64) -> Result<()> {
        ensure!(column >= self.column, "unordered generated ranges");
        unsigned(&mut self.ranges, column - self.column)?;
        self.column = column;
        Ok(())
    }

    /// The `"scopes"` and `"ranges"` members, or nothing without inlining.
    pub fn finish(mut self, end: u64) -> Result<Option<String>> {
        while !self.open.is_empty() {
            self.open.pop();
            self.item(b'F', &[])?;
            self.position(end)?;
        }
        if self.ranges.is_empty() {
            return Ok(None);
        }
        let mut scopes = Vec::with_capacity(self.files);
        for names in &self.scopes {
            if names.is_empty() {
                scopes.push(serde_json::Value::Null);
                continue;
            }
            // Zero-width scopes at the start of the source, like Binaryen's:
            // they only carry the function name.
            let mut text = Vec::new();
            let mut last_name = 0i64;
            for (index, name) in names.iter().enumerate() {
                if index > 0 {
                    text.push(b',');
                }
                text.push(b'B');
                unsigned(&mut text, 0x4 | u64::from(name.is_some()))?;
                text.extend_from_slice(b"AA");
                if let Some(name) = name {
                    signed(&mut text, i64::from(*name) - last_name)?;
                    last_name = i64::from(*name);
                }
                text.extend_from_slice(b",CAA");
            }
            scopes.push(serde_json::Value::String(String::from_utf8(text)?));
        }
        Ok(Some(format!(
            ",\"scopes\":{},\"ranges\":[\"{}\"]",
            serde_json::to_string(&scopes)?,
            String::from_utf8(self.ranges)?
        )))
    }
}

/// A decoded generated range with a resolved definition name.
#[derive(Clone, Debug)]
struct Decoded {
    start: u64,
    end: u64,
    name: Option<String>,
    call_site: Option<Location>,
    depth: usize,
}

/// Call stacks decoded from a map's `scopes` and `ranges`.
pub(super) struct Stacks {
    ranges: Vec<Decoded>,
}

impl Stacks {
    pub fn read(
        json: &serde_json::Value,
        names: &[String],
        files: usize,
        limits: super::Limits,
    ) -> Result<Option<Self>> {
        let Some(ranges) = json.get("ranges") else {
            return Ok(None);
        };
        let scopes = read_scopes(json.get("scopes"), names, files)?;
        let segments: Vec<&str> = match ranges {
            serde_json::Value::String(text) => vec![text],
            serde_json::Value::Array(list) => list
                .iter()
                .map(|value| value.as_str().context("invalid source-map ranges segment"))
                .collect::<Result<_>>()?,
            _ => bail!("invalid source-map ranges"),
        };
        let mut decoded = Vec::new();
        // Positions are ordered across segments; each segment restarts its
        // accumulators.
        for segment in segments {
            let mut column = 0u64;
            let mut definition = (0i64, 0i64);
            let mut open: Vec<Decoded> = Vec::new();
            for item in segment.split(',').filter(|item| !item.is_empty()) {
                let mut reader = item.as_bytes();
                let tag = read_unsigned(&mut reader)?;
                match tag {
                    // Range start.
                    4 => {
                        let flags = read_unsigned(&mut reader)?;
                        if flags & 1 != 0 {
                            ensure!(read_unsigned(&mut reader)? == 0, "Wasm generated ranges must stay on line 0");
                        }
                        column = column
                            .checked_add(read_unsigned(&mut reader)?)
                            .context("generated range overflow")?;
                        let mut name = None;
                        if flags & 2 != 0 {
                            let delta = read_signed(&mut reader)?;
                            let source = definition.0 + delta;
                            let scope = if delta == 0 {
                                definition.1 + read_signed(&mut reader)?
                            } else {
                                i64::try_from(read_unsigned(&mut reader)?)?
                            };
                            definition = (source, scope);
                            name = usize::try_from(source)
                                .ok()
                                .and_then(|source| scopes.get(source))
                                .and_then(|scopes| scopes.get(usize::try_from(scope).ok()?))
                                .cloned()
                                .context("generated range names an unknown scope")?;
                        }
                        ensure!(decoded.len() + open.len() < limits.rows, "source-map ranges exceed row budget");
                        open.push(Decoded {
                            start: column,
                            end: column,
                            name,
                            call_site: None,
                            depth: open.len(),
                        });
                    }
                    // Range end.
                    5 => {
                        let first = read_unsigned(&mut reader)?;
                        let delta = if reader.is_empty() {
                            first
                        } else {
                            ensure!(first == 0, "Wasm generated ranges must stay on line 0");
                            read_unsigned(&mut reader)?
                        };
                        column = column.checked_add(delta).context("generated range overflow")?;
                        let mut range = open.pop().context("unbalanced generated range end")?;
                        range.end = column;
                        decoded.push(range);
                    }
                    // Absolute call site.
                    8 => {
                        let file = u32::try_from(read_unsigned(&mut reader)?)?;
                        ensure!((file as usize) < files, "call site file out of bounds");
                        let line = u32::try_from(read_unsigned(&mut reader)?)?;
                        let column = u32::try_from(read_unsigned(&mut reader)?)?;
                        open.last_mut().context("call site outside a generated range")?.call_site =
                            Some(Location { file, line, column, context: 0 });
                    }
                    // Relative call sites need original scope extents, which
                    // neither Binaryen nor Kandelo writes.
                    9 => bail!("relative generated call sites are unsupported"),
                    // Bindings, sub-range bindings, vendor and unknown items.
                    _ => {}
                }
            }
            ensure!(open.is_empty(), "unterminated generated range");
        }
        // Parents end after their children, so order by start, then depth.
        decoded.sort_by_key(|range| (range.start, range.depth));
        Ok(Some(Self { ranges: decoded }))
    }

    /// For each mapping offset, in order, its stack as a context in
    /// `inlining`. `mapping_names` gives each segment's own name, which names
    /// the innermost frame.
    pub fn contexts(
        &self,
        offsets: &[(u64, Option<Option<String>>)],
        inlining: &mut Inlining,
        limits: super::Limits,
    ) -> Result<Vec<u32>> {
        let mut result = Vec::with_capacity(offsets.len());
        let mut next = 0;
        let mut active: Vec<&Decoded> = Vec::new();
        for (offset, mapping_name) in offsets {
            while next < self.ranges.len() && self.ranges[next].start <= *offset {
                active.push(&self.ranges[next]);
                next += 1;
            }
            active.retain(|range| range.start <= *offset && *offset < range.end);
            active.sort_by_key(|range| range.depth);
            let Some(mapping_name) = mapping_name else {
                result.push(0);
                continue;
            };
            let mut callers = Vec::new();
            let mut frame_name = active.first().and_then(|range| range.name.clone());
            for (index, range) in active.iter().enumerate() {
                let Some(site) = range.call_site else {
                    continue;
                };
                // A top-level range with a call site has no named caller.
                let name = if index == 0 { None } else { frame_name.clone() };
                callers.push(Frame {
                    name: name.map(|name| inlining.name(&name, limits)).transpose()?,
                    location: site,
                });
                frame_name = range.name.clone();
            }
            let name = mapping_name.clone().or(frame_name);
            let context = Context {
                callers,
                name: name.map(|name| inlining.name(&name, limits)).transpose()?,
            };
            result.push(inlining.context(context, limits)?);
        }
        Ok(result)
    }
}

/// Each source's placeholder scope names, in pre-order.
fn read_scopes(scopes: Option<&serde_json::Value>, names: &[String], files: usize) -> Result<Vec<Vec<Option<String>>>> {
    let Some(scopes) = scopes else {
        return Ok(vec![Vec::new(); files]);
    };
    let list = scopes.as_array().context("source-map scopes is not a list")?;
    ensure!(list.len() <= files, "source-map scopes exceed sources");
    let mut result = vec![Vec::new(); files];
    for (source, scope) in list.iter().enumerate() {
        let Some(text) = scope.as_str() else {
            ensure!(scope.is_null(), "invalid source-map scope");
            continue;
        };
        let mut name = 0i64;
        for item in text.split(',').filter(|item| !item.is_empty()) {
            let mut reader = item.as_bytes();
            if read_unsigned(&mut reader)? != 1 {
                continue;
            }
            let flags = read_unsigned(&mut reader)?;
            read_unsigned(&mut reader)?;
            read_unsigned(&mut reader)?;
            let mut scope_name = None;
            if flags & 1 != 0 {
                name += read_signed(&mut reader)?;
                scope_name = Some(
                    usize::try_from(name)
                        .ok()
                        .and_then(|index| names.get(index))
                        .context("source-map scope name out of bounds")?
                        .clone(),
                );
            }
            // A kind follows; placeholder scopes do not need it.
            result[source].push(scope_name);
        }
    }
    Ok(result)
}

const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn unsigned(output: &mut Vec<u8>, mut value: u64) -> Result<()> {
    loop {
        let mut digit = (value & 31) as usize;
        value >>= 5;
        if value != 0 {
            digit |= 32;
        }
        output.push(BASE64[digit]);
        if value == 0 {
            return Ok(());
        }
    }
}

fn signed(output: &mut Vec<u8>, value: i64) -> Result<()> {
    let magnitude = value
        .unsigned_abs()
        .checked_mul(2)
        .context("source-map delta overflow")?;
    unsigned(output, magnitude | u64::from(value < 0))
}

fn read_unsigned(reader: &mut &[u8]) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..65).step_by(5) {
        let (&byte, rest) = reader.split_first().context("truncated source-map scope value")?;
        *reader = rest;
        let digit = BASE64
            .iter()
            .position(|&candidate| candidate == byte)
            .context("invalid source-map base64")? as u64;
        ensure!(shift < 64 && (digit & 31) <= u64::MAX >> shift, "source-map scope value overflow");
        value |= (digit & 31) << shift;
        if digit & 32 == 0 {
            return Ok(value);
        }
    }
    bail!("source-map scope value overflow")
}

fn read_signed(reader: &mut &[u8]) -> Result<i64> {
    let value = read_unsigned(reader)?;
    let magnitude = i64::try_from(value >> 1).context("source-map scope value overflow")?;
    Ok(if value & 1 == 0 { magnitude } else { -magnitude })
}

#[cfg(test)]
mod tests {
    use super::super::{Limits, SourceMap};

    /// `(function, "file:line:column")` per frame, outermost first, 1-based.
    fn stack(map: &SourceMap, offset: u64) -> Vec<(Option<String>, String)> {
        let Some(location) = map.lookup(offset) else {
            return Vec::new();
        };
        map.inlining
            .frames(location)
            .into_iter()
            .map(|frame| {
                (
                    frame.name.map(|name| map.inlining.names[name as usize].clone()),
                    format!(
                        "{}:{}:{}",
                        map.files[frame.location.file as usize],
                        frame.location.line + 1,
                        frame.location.column + 1
                    ),
                )
            })
            .collect()
    }

    fn read(text: &str) -> SourceMap {
        SourceMap::read(text.as_bytes(), Limits::default()).unwrap()
    }

    fn named(frames: &[(&str, &str)]) -> Vec<(Option<String>, String)> {
        frames
            .iter()
            .map(|(name, at)| (Some(name.to_string()), at.to_string()))
            .collect()
    }

    // Maps written by Binaryen 134's wasm-opt --inlining
    // (.context research; one and three levels of inlining).
    const INLINED: &str = include_str!("../../tests/fixtures/source-maps/binaryen-134-inlined.map");
    const THREE: &str = include_str!("../../tests/fixtures/source-maps/binaryen-134-three-levels.map");
    const UNNAMED: &str =
        include_str!("../../tests/fixtures/source-maps/binaryen-134-inlined-unnamed.map");

    #[test]
    fn binaryen_call_stacks_decode_to_frames() {
        let map = read(INLINED);
        // The callee inlined into the caller: the caller at the call site,
        // then the callee's own line. (Binaryen's `;;@` text counts columns
        // from 0: these are its main.c:11:10 and util.c:2:7.)
        assert_eq!(
            stack(&map, 62),
            named(&[("caller", "main.c:11:11"), ("callee", "util.c:2:8")])
        );
        // Outside the inlined range there is one frame, which the module's
        // name section names.
        assert_eq!(stack(&map, 44).len(), 1);
        assert_eq!(stack(&map, 44)[0].0, None);

        let map = read(THREE);
        assert_eq!(
            stack(&map, 48),
            named(&[("a", "a.c:5:4"), ("b", "b.c:3:4"), ("c", "c.c:7:6")])
        );

        // Without names the frames are still there.
        let map = read(UNNAMED);
        let frames = stack(&map, 62);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].1, "main.c:11:11");
    }

    #[test]
    fn written_call_stacks_read_back_the_same() {
        for text in [INLINED, THREE, UNNAMED] {
            let map = read(text);
            let encoded = map.encode(1 << 20).unwrap();
            let again = SourceMap::read(encoded.bytes(), Limits::default()).unwrap();
            for offset in 0..200 {
                assert_eq!(stack(&map, offset), stack(&again, offset), "at {offset}");
            }
            // Translation moves stacks with their code.
            let moved = map.translate(|offset| offset + 10, 1 << 20).unwrap();
            let moved = SourceMap::read(moved.bytes(), Limits::default()).unwrap();
            for offset in 0..200 {
                assert_eq!(stack(&map, offset), stack(&moved, offset + 10), "at {offset}");
            }
        }
    }

    #[test]
    fn maps_without_inlining_stay_flat() {
        let map = read(r#"{"version":3,"sources":["a.c"],"names":[],"mappings":"UAAA,E"}"#);
        assert!(map.inlining.is_empty());
        let encoded = String::from_utf8(map.encode(4096).unwrap().bytes().to_vec()).unwrap();
        assert!(!encoded.contains("ranges"), "{encoded}");
    }

    #[test]
    fn malformed_ranges_fail_explicitly() {
        for ranges in [r#""ECQCA""#, r#"["FA"]"#, r#"["EGAAA,JA,FA"]"#, r#"{}"#] {
            let text = format!(
                r#"{{"version":3,"sources":["a.c"],"names":[],"mappings":"AAAA","scopes":["BEAA,CAA"],"ranges":{ranges}}}"#
            );
            assert!(SourceMap::read(text.as_bytes(), Limits::default()).is_err(), "{ranges}");
        }
    }
}
