//! The functions of one module, and what is at an instruction of it.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use wasmparser::{BinaryReader, Name, NameSectionReader};

use crate::{Limits, SECTION, SourceMap, read_section};

/// A module's bytes, wherever they are.
pub trait Source {
    fn len(&self) -> usize;
    /// Fill `out` with the bytes from `offset`, which the module has.
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<()>;
}

impl Source for [u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<()> {
        out.copy_from_slice(&self[offset..offset + out.len()]);
        Ok(())
    }
}

/// One-based, as people count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

/// One logical frame: a function that was inlined, or the engine frame's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFrame {
    pub name: Option<String>,
    pub location: SourceLocation,
    pub inlined: bool,
}

/// What is at an instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub index: u32,
    pub name: Option<String>,
    /// The innermost source position.
    pub location: Option<SourceLocation>,
    /// The logical frames there, innermost first; the last is the engine
    /// frame's own function, at the call into the first of the others. Empty
    /// without a position.
    pub frames: Vec<SourceFrame>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakpoint {
    pub pc: u64,
    pub location: SourceLocation,
}

#[derive(Debug)]
pub struct DebugInfo {
    pub sha256: [u8; 32],
    names: BTreeMap<u32, String>,
    imported: u32,
    /// Where each function's body is, in the file.
    bodies: Vec<(u64, u64)>,
    map: Option<SourceMap>,
}

const CUSTOM: u8 = 0;
const IMPORT: u8 = 2;
const CODE: u8 = 10;
const MAX_SECTIONS: usize = 4096;
const MAX_NAME_BYTES: usize = 4096;
const WINDOW: usize = 1 << 16;

/// Reads a part of the source from its start to its end.
struct Cursor<'s, S: ?Sized> {
    source: &'s S,
    at: usize,
    end: usize,
    window: Vec<u8>,
    window_at: usize,
}

impl<'s, S: Source + ?Sized> Cursor<'s, S> {
    fn new(source: &'s S, at: usize, end: usize) -> Self {
        Self { source, at, end, window: Vec::new(), window_at: at }
    }

    fn byte(&mut self) -> Result<u8> {
        ensure!(self.at < self.end, "truncated module");
        if self.at < self.window_at || self.at >= self.window_at + self.window.len() {
            self.window.resize(WINDOW.min(self.end - self.at), 0);
            self.source.read(self.at, &mut self.window)?;
            self.window_at = self.at;
        }
        self.at += 1;
        Ok(self.window[self.at - 1 - self.window_at])
    }

    fn u32(&mut self) -> Result<u32> {
        let mut value = 0;
        for shift in (0..32).step_by(7) {
            let byte = self.byte()?;
            ensure!(shift < 28 || byte < 16, "invalid number in the module");
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok(value)
    }

    fn skip(&mut self, length: u32) -> Result<()> {
        ensure!(length as usize <= self.end - self.at, "a part of the module exceeds it");
        self.at += length as usize;
        Ok(())
    }
}

fn load<S: Source + ?Sized>(source: &S, start: usize, end: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; end - start];
    source.read(start, &mut bytes)?;
    Ok(bytes)
}

impl DebugInfo {
    pub fn read(source: &(impl Source + ?Sized), limits: Limits) -> Result<Self> {
        let length = source.len();
        ensure!(length >= 8 && load(source, 0, 8)? == *b"\0asm\x01\0\0\0", "expected a core Wasm module");
        let (mut names, mut map, mut code, mut imports) = (None, None, None, None);
        let mut cursor = Cursor::new(source, 8, length);
        let mut sections = 0;
        while cursor.at < length {
            sections += 1;
            ensure!(sections <= MAX_SECTIONS, "too many sections");
            let id = cursor.byte()?;
            let size = cursor.u32()?;
            let start = cursor.at;
            cursor.skip(size)?;
            let end = cursor.at;
            match id {
                CUSTOM => {
                    let mut custom = Cursor::new(source, start, end);
                    let size = custom.u32()?;
                    let at = custom.at;
                    custom.skip(size)?;
                    let data = custom.at..end;
                    // No other name is as long as one of these.
                    let known = [("name", &mut names), (SECTION, &mut map)];
                    for (name, place) in known {
                        if size as usize == name.len() && load(source, at, at + name.len())? == name.as_bytes() {
                            ensure!(place.is_none(), "duplicate {name} section");
                            ensure!(data.len() <= limits.section_bytes, "{name} section exceeds budget");
                            *place = Some(data.clone());
                        }
                    }
                }
                IMPORT => imports = Some(start..end),
                CODE => {
                    ensure!(code.is_none(), "duplicate Code section");
                    code = Some(start..end);
                }
                _ => {}
            }
        }
        let Some(code) = code else { anyhow::bail!("expected one Code section") };
        let mut imported = 0;
        if let Some(range) = imports {
            let bytes = load(source, range.start, range.end)?;
            for import in wasmparser::ImportSectionReader::new(BinaryReader::new(&bytes, 0))?.into_imports() {
                imported += u32::from(matches!(import?.ty, wasmparser::TypeRef::Func(_)));
            }
        }
        let mut cursor = Cursor::new(source, code.start, code.end);
        let count = cursor.u32()? as usize;
        ensure!(count <= limits.rows, "too many functions");
        let mut bodies = Vec::with_capacity(count);
        for _ in 0..count {
            let size = cursor.u32()?;
            let start = cursor.at as u64;
            cursor.skip(size)?;
            bodies.push((start, cursor.at as u64));
        }
        ensure!(cursor.at == code.end, "unexpected bytes after the last function");
        let names = match names {
            Some(range) => {
                read_names(&load(source, range.start, range.end)?, imported as usize + bodies.len(), limits)?
            }
            None => BTreeMap::new(),
        };
        let (sha256, code_digest) = digests(source, code.clone(), map.is_some())?;
        let map = match map {
            Some(range) => {
                Some(read_section(&load(source, range.start, range.end)?, code, &code_digest, limits)?)
            }
            None => None,
        };
        Ok(Self { sha256, names, imported, bodies, map })
    }

    /// What is at the instruction at `pc`, an offset in the file, or in the
    /// function `index` without one. `None` if the function has no such
    /// instruction.
    pub fn resolve(&self, index: u32, pc: Option<u64>) -> Option<Found> {
        let (start, end) = *self.bodies.get(index.checked_sub(self.imported)? as usize)?;
        if pc.is_some_and(|pc| pc < start || pc >= end) {
            return None;
        }
        let name = self.names.get(&index).cloned();
        let mut found = Found { index, name, location: None, frames: Vec::new() };
        if let (Some(map), Some(location)) = (&self.map, pc.and_then(|pc| self.map.as_ref()?.lookup(pc))) {
            let place = |location| place(map, location);
            found.location = Some(place(location));
            let mut stack = map.inlining.frames(location);
            // The first is the engine frame's own function, which the module names.
            let outermost = stack.remove(0);
            found.frames.extend(stack.iter().rev().map(|frame| SourceFrame {
                name: frame.name.map(|name| map.inlining.names[name as usize].clone()),
                location: place(frame.location),
                inlined: true,
            }));
            found.frames.push(SourceFrame {
                name: found.name.clone(),
                location: place(outermost.location),
                inlined: false,
            });
        }
        Some(found)
    }

    /// The same for an offset in the file, whichever function it is in.
    pub fn resolve_pc(&self, pc: u64) -> Option<Found> {
        let body = self.bodies.partition_point(|(start, _)| *start <= pc).checked_sub(1)?;
        self.resolve(u32::try_from(body).ok()?.checked_add(self.imported)?, Some(pc))
    }

    /// The instructions where a debugger stops for a line, or a column of it.
    ///
    /// A name without a directory can be of several files. That is an error:
    /// any choice could stop in another library's `main.rs`.
    pub fn breakpoints(&self, file: &str, line: u32, column: Option<u32>) -> Result<Vec<Breakpoint>> {
        ensure!(!file.is_empty() && file.len() <= Limits::default().path_bytes && !file.contains('\0'),
            "invalid breakpoint filename");
        ensure!(line > 0, "invalid breakpoint line");
        ensure!(column != Some(0), "invalid breakpoint column");
        let Some(map) = &self.map else { return Ok(Vec::new()) };
        let mut matches: Vec<&str> = map.files.iter().map(String::as_str)
            .filter(|name| *name == file || (!file.starts_with('/')
                && name.strip_suffix(file).is_some_and(|directory| directory.ends_with('/'))))
            .collect();
        if matches.contains(&file) {
            matches = vec![file];
        }
        matches.sort_unstable();
        matches.dedup();
        ensure!(matches.len() <= 1, "ambiguous breakpoint filename {file:?}");
        let Some(&name) = matches.first() else { return Ok(Vec::new()) };
        let mut found = Vec::new();
        let segments = map.segments();
        for (row, &(pc, location)) in segments.iter().enumerate() {
            // Of several locations at one offset the last holds, as in `lookup`.
            if segments.get(row + 1).is_some_and(|(next, _)| *next == pc) {
                continue;
            }
            let Some(location) = location else { continue };
            let location = place(map, location);
            if location.file != name || location.line != line || column.is_some_and(|column| column != location.column) {
                continue;
            }
            if self.resolve_pc(pc).is_some_and(|found| found.location.is_some()) {
                ensure!(found.len() < 4096, "too many instructions for a breakpoint");
                found.push(Breakpoint { pc, location });
            }
        }
        Ok(found)
    }
}

fn place(map: &SourceMap, location: crate::Location) -> SourceLocation {
    SourceLocation {
        file: map.files[location.file as usize].clone(),
        line: location.line.saturating_add(1),
        column: location.column.saturating_add(1),
    }
}

fn read_names(section: &[u8], functions: usize, limits: Limits) -> Result<BTreeMap<u32, String>> {
    let mut names = BTreeMap::new();
    for subsection in NameSectionReader::new(BinaryReader::new(section, 0)) {
        let Name::Function(map) = subsection? else { continue };
        for naming in map {
            let naming = naming?;
            ensure!((naming.index as usize) < functions, "a name for a function that does not exist");
            ensure!(naming.name.len() <= MAX_NAME_BYTES && names.len() < limits.rows, "function names exceed budget");
            ensure!(names.insert(naming.index, naming.name.into()).is_none(), "duplicate function name");
        }
    }
    Ok(names)
}

/// The SHA-256 of the file, and of its code if a map needs that.
fn digests<S: Source + ?Sized>(source: &S, code: core::ops::Range<usize>, with_code: bool) -> Result<([u8; 32], [u8; 32])> {
    let (mut file, mut part) = (Sha256::new(), Sha256::new());
    let mut window = vec![0; WINDOW.min(source.len())];
    let mut at = 0;
    while at < source.len() {
        let length = window.len().min(source.len() - at);
        source.read(at, &mut window[..length])?;
        file.update(&window[..length]);
        if with_code {
            let (start, end) = (code.start.clamp(at, at + length), code.end.clamp(at, at + length));
            part.update(&window[start - at..end - at]);
        }
        at += length;
    }
    Ok((file.finalize().into(), part.finalize().into()))
}
