//! A program's own stack as the packet that `kandelo.stack.v1` and `.v2` give
//! it (docs/program-extensions.md, "Stack capture").
//!
//! Only a JavaScript engine can walk the stack, and it gives text. This reads
//! that text, and names each frame from the module.

use alloc::vec;
use alloc::vec::Vec;

use wasm_posix_program_abi::program_extensions::stack_v2 as wire;

use crate::DebugInfo;

/// More of an engine's text is not read. In UTF-16 units, as engines count.
const MAX_TEXT_UNITS: usize = 64 * 1024;
/// The greatest offset that JavaScript can say exactly.
const MAX_OFFSET: u64 = (1 << 53) - 1;

#[derive(Debug, PartialEq, Eq)]
struct EngineFrame<'t> {
    index: u32,
    pc: Option<u64>,
    name: Option<&'t str>,
}

/// The frame of a line: `at name (wasm://…:wasm-function[1]:0x2a)` in V8, and
/// `name@…:wasm-function[1]:0x2a` in the others. WebKit's ordinary stacks omit
/// the offset.
///
/// Only the place at the end of the line counts. A function's name can look like
/// a place, and a program chooses the names of its functions.
fn engine_frame(line: &str) -> Option<EngineFrame<'_>> {
    const PLACE: &str = "wasm-function[";
    if !line.trim_start().starts_with("at ") && !line.contains('@') {
        return None;
    }
    let end = line.trim_end();
    let end = end.strip_suffix(')').unwrap_or(end);
    let at = end.rfind(PLACE)?;
    if at != 0 && !end[..at].ends_with([':', '@']) {
        return None;
    }
    let (index, offset) = end[at + PLACE.len()..].split_once(']')?;
    let digits = |text: &str, hexadecimal: bool| {
        !text.is_empty() && text.bytes().all(|byte| if hexadecimal { byte.is_ascii_hexdigit() } else { byte.is_ascii_digit() })
    };
    if !digits(index, false) {
        return None;
    }
    let pc = match offset {
        "" => None,
        offset => {
            let offset = offset.strip_prefix(":0x").filter(|offset| digits(offset, true))?;
            Some(u64::from_str_radix(offset, 16).ok().filter(|pc| *pc <= MAX_OFFSET)?)
        }
    };
    let name = match line.split_once('@') {
        Some((name, _)) => Some(name),
        None => line.trim_start().strip_prefix("at ").and_then(|rest| Some(rest.split_once(" (")?.0)),
    };
    Some(EngineFrame { index: index.parse().ok()?, pc, name: name.map(str::trim).filter(|name| !name.is_empty()) })
}

fn engine_frames(text: &str, maximum: usize) -> (Vec<EngineFrame<'_>>, bool) {
    let mut units = 0;
    let cut = text.char_indices().find(|(_, character)| {
        units += character.len_utf16();
        units > MAX_TEXT_UNITS
    }).map(|(at, _)| at);
    let mut frames = Vec::new();
    for line in text[..cut.unwrap_or(text.len())].split('\n') {
        let Some(frame) = engine_frame(line) else { continue };
        if frames.len() == maximum {
            return (frames, true);
        }
        frames.push(frame);
    }
    (frames, cut.is_some())
}

/// What to put into a packet.
#[derive(Clone, Copy, Debug)]
pub struct Capture<'a> {
    /// The engine's text.
    pub text: &'a str,
    /// The program, or `None` while a frame can be of a library.
    pub module: Option<&'a DebugInfo>,
    /// Whether the program knows of inlined functions (version 2).
    pub inlined: bool,
    /// At least [`wire::HEADER_BYTES`].
    pub capacity: usize,
    pub maximum_frames: usize,
}

struct Record<'a> {
    name: Option<&'a str>,
    location: Option<&'a crate::SourceLocation>,
    inlined: bool,
}

fn put(packet: &mut [u8], at: u32, bytes: &[u8]) {
    packet[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
}

/// Every engine frame is one record, or with inlined functions one for each of
/// them, innermost first, and then its own. They are written together or not at
/// all.
pub fn capture(capture: Capture<'_>) -> Vec<u8> {
    let Capture { text, module, inlined, capacity, maximum_frames } = capture;
    let (frames, cut) = engine_frames(text, maximum_frames);
    let mut flags = if cut { wire::FLAG_TRUNCATED } else { 0 };
    let mut packet = vec![0; wire::HEADER_BYTES as usize];
    match module {
        Some(module) => put(&mut packet, 16, &module.sha256),
        None => flags |= wire::FLAG_MODULE_UNRESOLVED,
    }
    let mut count = 0;
    for frame in frames {
        let found = module.and_then(|module| module.resolve(frame.index, frame.pc));
        if found.is_none() {
            flags |= wire::FLAG_MODULE_UNRESOLVED;
        }
        // The engine's text names the function that the code belongs to, and
        // never one that was inlined into it.
        let own = found.as_ref().and_then(|found| found.name.as_deref()).or(frame.name);
        let records: Vec<Record<'_>> = match &found {
            Some(found) if inlined && !found.frames.is_empty() => found.frames.iter().map(|logical| Record {
                name: if logical.inlined { logical.name.as_deref() } else { own },
                location: Some(&logical.location),
                inlined: logical.inlined,
            }).collect(),
            found => vec![Record {
                name: own,
                location: found.as_ref().and_then(|found| found.location.as_ref()),
                inlined: false,
            }],
        };
        if count + records.len() > maximum_frames {
            flags |= wire::FLAG_TRUNCATED;
            break;
        }
        let start = packet.len();
        let mut names_cut = false;
        for record in &records {
            let name = record.name.unwrap_or_default();
            let short = &name[..name.floor_char_boundary(wire::MAX_NAME_BYTES as usize)];
            names_cut |= short.len() != name.len();
            let file = record.location.map(|location| &location.file[..]).unwrap_or_default();
            let mut frame_flags = if found.is_some() { wire::FRAME_MODULE_KNOWN } else { 0 };
            for (flag, set) in [
                (wire::FRAME_HAS_PC, frame.pc.is_some()),
                (wire::FRAME_HAS_NAME, !short.is_empty()),
                (wire::FRAME_HAS_SOURCE, record.location.is_some()),
                (wire::FRAME_INLINED, record.inlined),
            ] {
                frame_flags |= if set { flag } else { 0 };
            }
            let (line, column) = record.location.map_or((0, 0), |location| (location.line, location.column));
            for word in [frame.index, frame_flags] {
                packet.extend(word.to_le_bytes());
            }
            packet.extend(frame.pc.unwrap_or(0).to_le_bytes());
            for word in [line, column, short.len() as u32, file.len() as u32] {
                packet.extend(word.to_le_bytes());
            }
            packet.extend(short.as_bytes());
            packet.extend(file.as_bytes());
        }
        if packet.len() > capacity {
            packet.truncate(start);
            flags |= wire::FLAG_TRUNCATED;
            break;
        }
        flags |= if names_cut { wire::FLAG_TRUNCATED } else { 0 };
        count += records.len();
    }
    let version = if inlined { wire::VERSION } else { wasm_posix_program_abi::program_extensions::stack_v1::VERSION };
    let length = packet.len() as u32;
    put(&mut packet, 0, &wire::MAGIC.to_le_bytes());
    put(&mut packet, 4, &version.to_le_bytes());
    put(&mut packet, 6, &flags.to_le_bytes());
    put(&mut packet, 8, &(count as u32).to_le_bytes());
    put(&mut packet, 12, &length.to_le_bytes());
    packet
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    fn frame(index: u32, pc: impl Into<Option<u64>>, name: Option<&str>) -> Option<EngineFrame<'_>> {
        Some(EngineFrame { index, pc: pc.into(), name })
    }

    #[test]
    fn reads_the_lines_of_each_engine() {
        for (line, expected) in [
            ("    at inner (wasm://wasm/a:wasm-function[1]:0x32)", frame(1, 50, Some("inner"))),
            ("    at wasm://wasm/a:wasm-function[1]:0x32", frame(1, 50, None)),
            ("outer@file:wasm-function[2]:0x37", frame(2, 0x37, Some("outer"))),
            ("third@wasm-function[3]", frame(3, None, Some("third"))),
            ("@http://a/b.js:wasm-function[4]:0xFf  ", frame(4, 255, None)),
            // A name that looks like a place, and places that are none.
            ("    at x:wasm-function[9]:0x1 (wasm://wasm/a:wasm-function[1]:0x32)", frame(1, 50, Some("x:wasm-function[9]:0x1"))),
            ("    at wasm-function[9] (file:///a.js:1:2)", None),
            ("a@xwasm-function[1]", None),
            ("a@wasm-function[1]:0x", None),
            ("a@wasm-function[]:0x1", None),
            ("a@wasm-function[-1]", None),
            ("a@wasm-function[4294967296]", None),
            ("a@wasm-function[1]:0x20000000000000", None),
            ("wasm-function[1]:0x32", None),
            ("Error: something", None),
        ] {
            assert_eq!(engine_frame(line), expected, "{line}");
        }
    }

    #[test]
    fn a_stack_is_cut_at_the_limit_of_frames_and_of_text() {
        let line = "a@wasm-function[1]\n";
        let three = line.repeat(3);
        assert!(!engine_frames(&three, 3).1);
        let (frames, cut) = engine_frames(&three, 2);
        assert_eq!((frames.len(), cut), (2, true));
        let (_, cut) = engine_frames(&line.repeat(MAX_TEXT_UNITS), usize::MAX);
        assert!(cut);
        // Not in the middle of a character of two units.
        assert!(engine_frames(&"\u{1f600}".repeat(MAX_TEXT_UNITS), 1).1);
    }

    /// (index, flags, pc, line, column, name, file)
    type Read = (u32, u32, u64, u32, u32, String, String);

    fn read(packet: &[u8]) -> (u16, u16, Vec<Read>) {
        let word = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap());
        assert_eq!((word(0), word(12) as usize), (wire::MAGIC, packet.len()));
        let mut at = wire::HEADER_BYTES as usize;
        let mut records = Vec::new();
        for _ in 0..word(8) {
            let (name, file) = (word(at + 24) as usize, word(at + 28) as usize);
            let text = |from: usize, length: usize| String::from_utf8(packet[from..from + length].to_vec()).unwrap();
            records.push((word(at), word(at + 4), u64::from(word(at + 8)), word(at + 16), word(at + 20),
                text(at + 32, name), text(at + 32 + name, file)));
            at += 32 + name + file;
        }
        assert_eq!(at, packet.len());
        (word(4) as u16, (word(4) >> 16) as u16, records)
    }

    fn module() -> DebugInfo {
        let wasm = include_bytes!("../../fork-instrument/tests/fixtures/source-maps/binaryen-134-inlined.wasm");
        let map = include_bytes!("../../fork-instrument/tests/fixtures/source-maps/binaryen-134-inlined.map");
        DebugInfo::read(&crate::tests::with_map(wasm, map, 2)[..], Default::default()).unwrap()
    }

    #[test]
    fn inlined_functions_come_before_their_engine_frame() {
        let module = module();
        let index = module.resolve_pc(62).unwrap().index;
        let own = module.resolve_pc(62).unwrap().name.unwrap_or_else(|| "engine".into());
        let text = alloc::format!("engine@wasm-function[{index}]:0x3e\nother@wasm-function[{index}]");
        let known = wire::FRAME_HAS_PC | wire::FRAME_HAS_NAME | wire::FRAME_HAS_SOURCE | wire::FRAME_MODULE_KNOWN;
        let whole = Capture { text: &text, module: Some(&module), inlined: true, capacity: 65536, maximum_frames: 8 };
        let callee = (index, known | wire::FRAME_INLINED, 62, 2, 8, "callee".into(), "util.c".into());
        let caller = (index, known, 62, 11, 11, own.clone(), "main.c".into());
        let (version, flags, records) = read(&capture(whole));
        assert_eq!((version, flags), (2, 0));
        assert_eq!(records[..2], [callee, caller]);
        assert_eq!((records.len(), records[2].2, &records[2].6[..]), (3, 0, ""));

        // Version 1 has one record for the frame, at the innermost position.
        let (version, _, records) = read(&capture(Capture { inlined: false, ..whole }));
        assert_eq!((version, records.len()), (1, 2));
        assert_eq!(records[0], (index, known, 62, 2, 8, own, "util.c".into()));

        // Not one of the two alone, for want of frames or of room.
        for small in [Capture { maximum_frames: 1, ..whole }, Capture { capacity: 48 + 32 + 12, ..whole }] {
            assert_eq!(read(&capture(small)), (2, wire::FLAG_TRUNCATED, vec![]));
        }
        // Of an unknown module, only what the engine says.
        let (_, flags, records) = read(&capture(Capture { module: None, ..whole }));
        assert_eq!(flags, wire::FLAG_MODULE_UNRESOLVED);
        assert_eq!(records[0], (index, wire::FRAME_HAS_PC | wire::FRAME_HAS_NAME, 62, 0, 0, "engine".into(), String::new()));
    }

    #[test]
    fn a_long_name_is_cut_between_characters() {
        let name = "\u{e9}".repeat(3000);
        let text = alloc::format!("{name}@wasm-function[0]");
        let (_, flags, records) = read(&capture(Capture {
            text: &text, module: None, inlined: true, capacity: 65536, maximum_frames: 1,
        }));
        assert_eq!(flags, wire::FLAG_MODULE_UNRESOLVED | wire::FLAG_TRUNCATED);
        assert_eq!(records[0].5.len(), wire::MAX_NAME_BYTES as usize);
    }
}
