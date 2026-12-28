//! What a WebAssembly module says of its own functions: their names, where each
//! is in the file, and the source line of each instruction.
//!
//! Paths are diagnostic text only: nothing here reads a source file.
#![cfg_attr(target_arch = "wasm32", no_std)]

extern crate alloc;

mod module;
mod scopes;
mod source_map;
mod stack;

use alloc::vec::Vec;
use core::ops::Range;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use wasmparser::{Parser, Payload};

pub use module::{Breakpoint, DebugInfo, Found, SourceFrame, Source, SourceLocation};
pub use scopes::{Context as InlinedStack, Frame, Inlining};
pub use source_map::SourceMap;
pub use stack::{Capture, capture};

/// Optional, additive diagnostic metadata. Appended after Code, so embedding
/// it cannot move the instruction offsets described by the map.
///
/// "KDBG", the version, three zeros; u64 offset of the Code section's contents;
/// their SHA-256; a source map (JSON).
pub const SECTION: &str = "kandelo.debug.lines";
/// Version 1 is a flat map. Version 2 adds inlined call stacks in the
/// scopes proposal's `scopes` and `ranges` (the 2026-11-10 shape); a map
/// without inlined code keeps version 1, so older readers still use it.
pub const MAP_MAGIC: &[u8; 8] = b"KDBG\x01\0\0\0";
pub const MAP_MAGIC_STACKS: &[u8; 8] = b"KDBG\x02\0\0\0";
pub const MAP_HEADER_BYTES: usize = 48;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub section_bytes: usize,
    pub rows: usize,
    pub files: usize,
    pub path_bytes: usize,
    pub total_path_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            section_bytes: 64 * 1024 * 1024,
            rows: 1_000_000,
            files: 4096,
            path_bytes: 16 * 1024,
            total_path_bytes: 4 * 1024 * 1024,
        }
    }
}

/// File indices refer to the map's `files`; line and column are zero-based.
/// A zero column also represents DWARF's left-edge location. A nonzero
/// `context` names the inlined call stack the location is in
/// ([`Inlining::contexts`]); 0 is code that was not inlined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Location {
    pub file: u32,
    pub line: u32,
    pub column: u32,
    pub context: u32,
}

/// Read the contents of a [`SECTION`] for the module whose code has this place
/// and digest.
fn read_section(data: &[u8], code: Range<usize>, digest: &[u8], limits: Limits) -> Result<SourceMap> {
    ensure!(
        data.len() >= MAP_HEADER_BYTES && (&data[..8] == MAP_MAGIC || &data[..8] == MAP_MAGIC_STACKS),
        "unsupported embedded source-map format"
    );
    ensure!(
        u64::from_le_bytes(data[8..16].try_into().unwrap()) == code.start as u64,
        "stale embedded source map: Code section moved"
    );
    ensure!(
        &data[16..MAP_HEADER_BYTES] == digest,
        "stale embedded source map: executable code changed"
    );
    let mut map = SourceMap::read(&data[MAP_HEADER_BYTES..], limits)?;
    map.check_offsets(code)?;
    Ok(map)
}

/// The map in a module, or `None` without one.
pub fn embedded_map(input: &[u8], limits: Limits) -> Result<Option<SourceMap>> {
    ensure!(
        input.starts_with(b"\0asm\x01\0\0\0"),
        "debug locations require a core Wasm module"
    );
    let mut sections = Vec::new();
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::CustomSection(section) = payload? {
            if section.name() == SECTION {
                sections.push(section.data());
            }
        }
    }
    match sections[..] {
        [] => Ok(None),
        [data] => {
            let code = code_range(input)?;
            read_section(data, code.clone(), &Sha256::digest(&input[code]), limits).map(Some)
        }
        _ => bail!("duplicate embedded source map"),
    }
}

/// Where the contents of a module's Code section are.
pub fn code_range(input: &[u8]) -> Result<Range<usize>> {
    let mut found = None;
    for payload in Parser::new(0).parse_all(input) {
        if let Payload::CodeSectionStart { range, .. } = payload? {
            found = Some(range);
            break;
        }
    }
    found.context("debug locations require a Code section")
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::{String, ToString};
    use alloc::{format, vec};

    /// `wasm` with this map of it.
    pub(crate) fn with_map(wasm: &[u8], map: &[u8], version: u8) -> Vec<u8> {
        let code = code_range(wasm).unwrap();
        let mut data = vec![SECTION.len() as u8];
        data.extend(SECTION.as_bytes());
        data.extend([b'K', b'D', b'B', b'G', version, 0, 0, 0]);
        data.extend((code.start as u64).to_le_bytes());
        data.extend(Sha256::digest(&wasm[code]));
        data.extend(map);
        let mut out = wasm.to_vec();
        out.push(0);
        let mut length = data.len();
        while length >= 0x80 {
            out.push(length as u8 | 0x80);
            length >>= 7;
        }
        out.push(length as u8);
        out.extend(data);
        out
    }

    fn vlq(value: i64) -> String {
        let mut rest = value.unsigned_abs() << 1 | u64::from(value < 0);
        let mut out = String::new();
        loop {
            let digit = (rest & 31) as usize | if rest > 31 { 32 } else { 0 };
            out.push(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"[digit] as char);
            rest >>= 5;
            if rest == 0 { return out; }
        }
    }

    /// Two functions with one `nop` each, on line 4 of one file each, at column
    /// 1 and 2; and where the two instructions are.
    fn two(files: [&str; 2]) -> (Vec<u8>, Vec<u8>, [u64; 2]) {
        let wasm = wat::parse_str("(module (func $a nop) (func $b nop))").unwrap();
        let start = code_range(&wasm).unwrap().start as i64;
        let pcs = [start + 3, start + 7];
        let segments = [[start + 3, 0, 3, 0], [1, 0, 0, 0], [3, 1, 0, 1], [1, 0, 0, 0]];
        let mappings: Vec<String> = segments.iter().enumerate().map(|(index, fields)| {
            fields[..if index % 2 == 0 { 4 } else { 1 }].iter().map(|field| vlq(*field)).collect()
        }).collect();
        let map = format!(r#"{{"version":3,"sources":[{:?},{:?}],"names":[],"mappings":"{}"}}"#, files[0], files[1], mappings.join(","));
        (with_map(&wasm, map.as_bytes(), 1), wasm, pcs.map(|pc| pc as u64))
    }

    fn read(bytes: &[u8]) -> Result<DebugInfo> {
        DebugInfo::read(bytes, Limits::default())
    }

    fn at(file: &str, line: u32, column: u32) -> SourceLocation {
        SourceLocation { file: file.to_string(), line, column }
    }

    #[test]
    fn a_breakpoint_needs_one_file_and_a_mapped_instruction() {
        let (bytes, _, pcs) = two(["/crate-a/src/main.rs", "/crate-b/src/main.rs"]);
        let info = read(&bytes).unwrap();
        assert!(info.breakpoints("main.rs", 4, None).unwrap_err().to_string().contains("ambiguous"));
        assert_eq!(info.breakpoints("crate-a/src/main.rs", 4, None).unwrap(),
            [Breakpoint { pc: pcs[0], location: at("/crate-a/src/main.rs", 4, 1) }]);
        assert_eq!(info.breakpoints("/crate-b/src/main.rs", 4, Some(2)).unwrap(),
            [Breakpoint { pc: pcs[1], location: at("/crate-b/src/main.rs", 4, 2) }]);
        for (file, line, column) in [("/crate-b/src/main.rs", 4, Some(1)), ("/missing/main.rs", 4, None),
            ("/crate-a/src/main.rs", 5, None), ("ain.rs", 4, None)] {
            assert_eq!(info.breakpoints(file, line, column).unwrap(), []);
        }
        for (file, line, column) in [("", 4, None), ("main.rs\0", 4, None), ("main.rs", 0, None), ("main.rs", 4, Some(0))] {
            assert!(info.breakpoints(file, line, column).unwrap_err().to_string().starts_with("invalid breakpoint"));
        }
        // One file that the map names twice is one file.
        let (bytes, _, pcs) = two(["/src/main.rs", "/src/main.rs"]);
        let found = read(&bytes).unwrap().breakpoints("main.rs", 4, None).unwrap();
        assert_eq!(found.iter().map(|breakpoint| breakpoint.pc).collect::<Vec<_>>(), pcs);
    }

    #[test]
    fn an_instruction_is_found_only_in_its_function() {
        let (bytes, wasm, pcs) = two(["a.rs", "b.rs"]);
        let info = read(&bytes).unwrap();
        let found = info.resolve_pc(pcs[1]).unwrap();
        assert_eq!((found.index, found.name.as_deref(), &found.location), (1, Some("b"), &Some(at("b.rs", 4, 2))));
        assert_eq!(info.resolve(1, Some(pcs[1])), Some(found));
        assert_eq!(info.resolve(0, Some(pcs[1])), None);
        assert_eq!(info.resolve(2, None), None);
        assert_eq!(info.resolve(0, None).unwrap().location, None);
        assert_eq!(info.resolve_pc(pcs[0] + 1).unwrap().location, None);
        let code = code_range(&wasm).unwrap();
        for pc in [0, code.start as u64, code.end as u64, u64::MAX] {
            assert_eq!(info.resolve_pc(pc), None, "{pc}");
        }
        // Without a map the names are left.
        let info = read(&wasm).unwrap();
        assert_eq!(info.resolve_pc(pcs[0]).unwrap().name.as_deref(), Some("a"));
        assert_eq!(info.breakpoints("a.rs", 4, None).unwrap(), []);
    }

    #[test]
    fn imported_functions_have_the_first_numbers() {
        let wasm = wat::parse_str(r#"(module (import "a" "f" (func $f)) (import "a" "m" (memory 1)) (func $g nop))"#).unwrap();
        let info = read(&wasm).unwrap();
        assert_eq!(info.resolve(0, None), None);
        assert_eq!(info.resolve(1, None).unwrap().name.as_deref(), Some("g"));
        assert_eq!(info.sha256[..], Sha256::digest(&wasm)[..]);
    }

    #[test]
    fn a_map_of_other_code_and_a_broken_module_are_errors() {
        let (bytes, wasm, _) = two(["a.rs", "b.rs"]);
        let at = bytes.windows(4).position(|window| window == b"KDBG").unwrap();
        let changed = |offset: usize| {
            let mut bytes = bytes.clone();
            bytes[offset] ^= 0x10;
            read(&bytes).unwrap_err().to_string()
        };
        assert!(changed(at + 4).contains("unsupported"));
        assert!(changed(at + 8).contains("Code section moved"));
        assert!(changed(at + 20).contains("executable code changed"));
        let twice = with_map(&bytes, br#"{"version":3,"sources":[],"mappings":""}"#, 1);
        assert!(read(&twice).unwrap_err().to_string().contains("duplicate"));
        for length in 0..wasm.len() {
            let _ = read(&wasm[..length]);
        }
        assert!(read(b"\0asm\x01\0\0\0").unwrap_err().to_string().contains("Code section"));
    }

    #[test]
    fn three_inlined_levels_come_innermost_first() {
        let wasm = include_bytes!("../../fork-instrument/tests/fixtures/source-maps/binaryen-134-three-levels.wasm");
        let map = include_bytes!("../../fork-instrument/tests/fixtures/source-maps/binaryen-134-three-levels.map");
        let found = read(&with_map(wasm, map, 2)).unwrap().resolve_pc(48).unwrap();
        let frames: Vec<_> = found.frames.iter()
            .map(|frame| (frame.inlined, frame.name.clone().filter(|_| frame.inlined), frame.location.clone())).collect();
        assert_eq!(frames, [
            (true, Some("c".into()), at("c.c", 7, 6)),
            (true, Some("b".into()), at("b.c", 3, 4)),
            (false, None, at("a.c", 5, 4)),
        ]);
    }
}
