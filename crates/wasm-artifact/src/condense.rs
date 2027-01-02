//! A small copy of a module that answers every question of this crate as the
//! module itself does.
//!
//! WHY: the readers here take a module as one slice. Neither the kernel nor a
//! module beside it has a program of the host as one, and copying 50 MB to look
//! at its names would cost more than the reading. Code, data and debug
//! information are nearly all of a program, and this crate reads hardly any of
//! them. The copy keeps the numbering, so it is a module of its own that the
//! same readers take: a function that nobody reads has an empty body, a data
//! segment that nobody reads no bytes, and a custom section that nobody reads
//! no contents.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use wasm_posix_program_abi::abi;
use wasmparser::{BinaryReader, ConstExpr, Export, ExternalKind, FunctionBody, Parser, Payload, TypeRef};

use crate::facts::{FactsError, MAX_MARKER_WRAPPER_DEPTH, MarkerAnswer, read_marker_body};

/// A module's bytes, wherever they are.
pub trait Source {
    fn len(&self) -> usize;
    /// Fill `out` with the bytes from `offset`, which the module has.
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), FactsError>;
}

impl Source for [u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), FactsError> {
        out.copy_from_slice(&self[offset..offset + out.len()]);
        Ok(())
    }
}

const TYPE_TO_EXPORT: core::ops::RangeInclusive<u8> = 1..=7;
const CUSTOM: u8 = 0;
pub(crate) const EXPORT: u8 = 7;
pub(crate) const START: u8 = 8;
const CODE: u8 = 10;
const DATA: u8 = 11;
const DATA_COUNT: u8 = 12;
const TAG: u8 = 13;

/// `(size 2) (no locals) end`.
const EMPTY_BODY: [u8; 3] = [2, 0, 0x0b];
const PASSIVE: u32 = 1;

/// Whether some reader of this crate looks into the custom section `name`.
/// The copy keeps the name of every other one.
fn is_read(name: &[u8]) -> bool {
    [
        abi::WPK_FORK_CAPABILITIES_SECTION,
        abi::WPK_FORK_LINKED_FRAME_FORMAT_SECTION,
        abi::WPK_FORK_RESUME_HEADER_SECTION,
        abi::WPK_FORK_MODULE_STATE_FORMAT_SECTION,
        abi::WPK_FORK_EXCEPTION_CODEC_SECTION,
        abi::WPK_FORK_IMPORTED_GLOBALS_SECTION,
        abi::WPK_FORK_IMPORTED_TABLES_SECTION,
        abi::WPK_FORK_STATIC_ROOT_CATALOG_SECTION,
        abi::WPK_FORK_UNWIND_TRANSPORT_SECTION,
        abi::WPK_FORK_BOUNDARIES_SECTION,
        crate::loading::CONTRACT_SECTION,
        wasm_posix_program_abi::program_extensions::memory_group_v3::SECTION,
        crate::ABI_CONTRACT_SECTION,
        crate::original_program::ORIGINAL_REFERENCE_SECTION,
        crate::library::LINKED_LIBRARIES,
    ]
    .iter()
    .any(|read| read.as_bytes() == name)
}

fn malformed() -> FactsError {
    FactsError("malformed WebAssembly module: unexpected end".into())
}

/// Reads forward through a source, a window at a time.
pub(crate) struct Cursor<'s, S: ?Sized> {
    source: &'s S,
    at: usize,
    window: Vec<u8>,
    window_at: usize,
}

const WINDOW: usize = 4096;

impl<'s, S: Source + ?Sized> Cursor<'s, S> {
    /// At the first section.
    pub fn after_header(source: &'s S) -> Self {
        Self { source, at: 8, window: Vec::new(), window_at: 0 }
    }

    pub fn at(&self) -> usize {
        self.at
    }

    pub fn byte(&mut self) -> Result<u8, FactsError> {
        Ok(self.take(1)?[0])
    }

    /// The next `length` bytes, which must be there.
    pub fn take(&mut self, length: u32) -> Result<&[u8], FactsError> {
        let from = self.at;
        self.skip(length)?;
        self.at = from;
        self.peek(length as usize)?;
        self.at += length as usize;
        let start = from - self.window_at;
        Ok(&self.window[start..start + length as usize])
    }

    /// The next bytes, at most `wanted` of them and fewer at the end.
    fn peek(&mut self, wanted: usize) -> Result<&[u8], FactsError> {
        let wanted = wanted.min(self.source.len().saturating_sub(self.at));
        let have = self.window_at..self.window_at + self.window.len();
        if self.at < have.start || self.at + wanted > have.end {
            let length = wanted.max(WINDOW).min(self.source.len() - self.at);
            self.window.resize(length, 0);
            self.source.read(self.at, &mut self.window)?;
            self.window_at = self.at;
        }
        let start = self.at - self.window_at;
        Ok(&self.window[start..start + wanted])
    }

    pub fn var_u32(&mut self) -> Result<u32, FactsError> {
        let mut reader = BinaryReader::new(self.peek(5)?, 0);
        let value = reader.read_var_u32().map_err(|_| malformed())?;
        self.at += reader.current_position();
        Ok(value)
    }

    pub fn skip(&mut self, length: u32) -> Result<(), FactsError> {
        self.at = self.at.checked_add(length as usize).filter(|at| *at <= self.source.len()).ok_or_else(malformed)?;
        Ok(())
    }

    fn append(&mut self, length: u32, out: &mut Vec<u8>) -> Result<(), FactsError> {
        let from = self.at;
        self.skip(length)?;
        let start = out.len();
        out.resize(start + length as usize, 0);
        self.source.read(from, &mut out[start..])
    }
}

pub(crate) fn put_var_u32(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn count_bytes(contents: &[u8]) -> usize {
    1 + contents.iter().take_while(|byte| **byte & 0x80 != 0).count()
}

fn put_section(id: u8, contents: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    put_var_u32(contents.len() as u32, out);
    out.extend_from_slice(contents);
}

/// Where a section is in the file.
#[derive(Debug)]
pub(crate) struct Section {
    pub id: u8,
    pub start: usize,
    pub contents: usize,
    pub end: usize,
    /// The length of the number of entries that the contents begin with, for a
    /// section that is copied whole.
    pub count_bytes: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Condensed {
    pub module: Vec<u8>,
    /// The contents of the whole export section of a library. Its copy in
    /// `module` has only what [`belongs_to_toolchain`].
    ///
    /// WHY: LLVM's library exports about 100,000 names, and the facts keep each
    /// of them five times.
    pub exports: Vec<u8>,
    /// All but the custom sections.
    pub sections: Vec<Section>,
}

/// Copy what this crate reads of the program `source`.
pub fn condense(source: &(impl Source + ?Sized)) -> Result<Vec<u8>, FactsError> {
    copy(source, is_read, false).map(|condensed| condensed.module)
}

/// Whether an export can be one of the instrumentation, the linker or the
/// library loader, and not only a symbol of the library.
fn belongs_to_toolchain(name: &str) -> bool {
    ["__", "wpk_", "asyncify_", "kandelo"].iter().any(|start| name.starts_with(start))
}

fn toolchain_exports(contents: &[u8]) -> Result<Vec<u8>, FactsError> {
    let mut reader = BinaryReader::new(contents, 0);
    let (mut count, mut entries) = (0, Vec::new());
    for _ in 0..reader.read_var_u32().map_err(|_| malformed())? {
        let from = reader.original_position();
        if belongs_to_toolchain(reader.read::<Export<'_>>().map_err(|_| malformed())?.name) {
            count += 1;
            entries.extend_from_slice(&contents[from..reader.original_position()]);
        }
    }
    let mut section = Vec::new();
    put_var_u32(count, &mut section);
    section.extend(entries);
    Ok(section)
}

/// The same for a shared library.
pub(crate) fn condense_library(source: &(impl Source + ?Sized)) -> Result<Condensed, FactsError> {
    copy(source, |name| is_read(name) || crate::library::SECTIONS.iter().any(|read| read.as_bytes() == name), true)
}

fn copy(source: &(impl Source + ?Sized), is_read: impl Fn(&[u8]) -> bool, library: bool) -> Result<Condensed, FactsError> {
    let mut cursor = Cursor { source, at: 0, window: Vec::new(), window_at: 0 };
    if !crate::is_wasm_module(cursor.peek(8)?) {
        return Err(FactsError("not a WebAssembly module".into()));
    }
    let mut out = Vec::new();
    cursor.append(8, &mut out)?;
    let (mut sections, mut exports) = (Vec::new(), Vec::new());
    while cursor.at < source.len() {
        let start = cursor.at;
        let id = cursor.peek(1)?[0];
        cursor.at += 1;
        let length = cursor.var_u32()?;
        let contents = cursor.at;
        cursor.skip(length)?;
        let end = core::mem::replace(&mut cursor.at, contents);
        match id {
            CUSTOM => {
                let name_length = cursor.var_u32()?;
                let mut section = Vec::new();
                put_var_u32(name_length, &mut section);
                if name_length as usize > end - cursor.at {
                    return Err(malformed());
                }
                let name_at = section.len();
                cursor.append(name_length, &mut section)?;
                if is_read(&section[name_at..]) {
                    cursor.append((end - cursor.at) as u32, &mut section)?;
                }
                put_section(CUSTOM, &section, &mut out);
            }
            CODE => {
                let section = code(&mut cursor, end, &out)?;
                put_section(CODE, &section, &mut out);
            }
            DATA => {
                let section = data(&mut cursor, end)?;
                put_section(DATA, &section, &mut out);
            }
            EXPORT if library => {
                cursor.append(length, &mut exports)?;
                let count_bytes = count_bytes(&exports);
                sections.push(Section { id, start, contents, end, count_bytes });
                put_section(EXPORT, &toolchain_exports(&exports)?, &mut out);
            }
            _ if TYPE_TO_EXPORT.contains(&id) || matches!(id, START | DATA_COUNT | TAG) => {
                out.push(id);
                put_var_u32(length, &mut out);
                let copied = out.len();
                cursor.append(length, &mut out)?;
                let count_bytes = count_bytes(&out[copied..]);
                sections.push(Section { id, start, contents, end, count_bytes });
            }
            // Elements. Nothing here reads them.
            _ => {}
        }
        cursor.at = end;
    }
    Ok(Condensed { module: out, exports, sections })
}

/// The functions whose bodies hold a program's declarations, and how many
/// functions it imports. `head` has the sections before the code.
fn declarations(head: &[u8]) -> Result<(Vec<u32>, u32), FactsError> {
    let mut imported = 0;
    let mut wanted = Vec::new();
    for payload in Parser::new(0).parse_all(head) {
        match payload {
            Ok(Payload::ImportSection(section)) => {
                imported += section.into_imports().flatten()
                    .filter(|import| matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)))
                    .count() as u32;
            }
            Ok(Payload::ExportSection(section)) => {
                wanted.extend(section.into_iter().flatten()
                    .filter(|export| export.kind == ExternalKind::Func
                        && [abi::ABI_KERNEL_EXPORT, abi::THREAD_SLOT_DECL_EXPORT].contains(&export.name))
                    .map(|export| export.index));
            }
            Ok(_) => {}
            // Whoever reads the copy says what is wrong with it.
            Err(_) => break,
        }
    }
    Ok((wanted, imported))
}

fn code(cursor: &mut Cursor<'_, impl Source + ?Sized>, end: usize, head: &[u8]) -> Result<Vec<u8>, FactsError> {
    let count = cursor.var_u32()?;
    let mut bodies = Vec::new();
    for _ in 0..count {
        let length = cursor.var_u32()?;
        bodies.push((cursor.at, length));
        cursor.skip(length)?;
        if cursor.at > end {
            return Err(malformed());
        }
    }
    let (wanted, imported) = declarations(head)?;
    let mut kept: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    for mut function in wanted {
        // A declaration may be a call away: see `read_i32_const_export`.
        for _ in 0..=MAX_MARKER_WRAPPER_DEPTH {
            let Some(ordinal) = function.checked_sub(imported) else { break };
            let Some(&(at, length)) = bodies.get(ordinal as usize) else { break };
            cursor.at = at;
            let mut body = Vec::new();
            cursor.append(length, &mut body)?;
            let answer = read_marker_body(&FunctionBody::new(BinaryReader::new(&body, 0)));
            kept.insert(ordinal, body);
            match answer {
                Some(MarkerAnswer::Call(callee)) => function = callee,
                _ => break,
            }
        }
    }
    let mut section = Vec::new();
    put_var_u32(count, &mut section);
    for ordinal in 0..count {
        match kept.get(&ordinal) {
            Some(body) => {
                put_var_u32(body.len() as u32, &mut section);
                section.extend_from_slice(body);
            }
            None => section.extend_from_slice(&EMPTY_BODY),
        }
    }
    Ok(section)
}

fn data(cursor: &mut Cursor<'_, impl Source + ?Sized>, end: usize) -> Result<Vec<u8>, FactsError> {
    let count = cursor.var_u32()?;
    let mut section = Vec::new();
    put_var_u32(count, &mut section);
    for _ in 0..count {
        let flags = cursor.var_u32()?;
        put_var_u32(flags, &mut section);
        if flags != PASSIVE {
            if flags == 2 {
                put_var_u32(cursor.var_u32()?, &mut section);
            }
            // An address, which is a few instructions.
            let mut reader = BinaryReader::new(cursor.peek(256)?, 0);
            reader.read::<ConstExpr<'_>>().map_err(|_| malformed())?;
            let length = reader.current_position() as u32;
            cursor.append(length, &mut section)?;
        }
        let length = cursor.var_u32()?;
        cursor.skip(length)?;
        let after = cursor.at;
        if after > end {
            return Err(malformed());
        }
        // The one that says where the program looks for its libraries.
        cursor.at = after - length as usize;
        if cursor.peek(length.min(4) as usize)? == crate::library::PROGRAM_LIBRARIES_MAGIC {
            put_var_u32(length, &mut section);
            cursor.append(length, &mut section)?;
        } else {
            section.push(0);
            cursor.at = after;
        }
    }
    Ok(section)
}
