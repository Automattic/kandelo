//! Native decoder/ownership tests. Actual VM capture is tested by the host.
extern crate alloc;
#[path = "../../../sdk/rust/std-overlay/backtrace/src/backtrace/kandelo.rs"]
mod kandelo;
#[path = "../../../sdk/rust/std-overlay/backtrace/src/backtrace/kandelo_wire.rs"]
mod wire;
pub struct Frame { inner: kandelo::Frame }
#[unsafe(no_mangle)]
extern "C" fn __kandelo_stack_capture_v2(_: *mut u8, _: u32, _: u32) -> i32 { -22 }

fn u32_at(bytes: &mut [u8], offset: u32, value: u32) { bytes[offset as usize..offset as usize + 4].copy_from_slice(&value.to_le_bytes()); }

struct Record { function: u32, flags: u32, pc: u64, line: u32, column: u32, name: &'static [u8], file: &'static [u8] }
const SOURCED: u32 = wire::FRAME_HAS_PC | wire::FRAME_HAS_NAME | wire::FRAME_HAS_SOURCE | wire::FRAME_MODULE_KNOWN;

fn packet_of(records: &[Record]) -> Vec<u8> {
    let mut bytes = vec![0; wire::HEADER_BYTES as usize];
    u32_at(&mut bytes, 0, wire::MAGIC);
    bytes[wire::VERSION_OFFSET as usize..wire::VERSION_OFFSET as usize + 2].copy_from_slice(&(wire::VERSION as u16).to_le_bytes());
    u32_at(&mut bytes, wire::COUNT_OFFSET, records.len() as u32);
    bytes[wire::MODULE_HASH_OFFSET as usize..wire::HEADER_BYTES as usize].fill(7);
    for record in records {
        let base = bytes.len() as u32;
        bytes.resize(bytes.len() + wire::FRAME_HEADER_BYTES as usize, 0);
        u32_at(&mut bytes, base, record.function);
        u32_at(&mut bytes, base + wire::FRAME_FLAGS_OFFSET, record.flags);
        bytes[(base + wire::FRAME_PC_OFFSET) as usize..(base + wire::FRAME_PC_OFFSET + 8) as usize].copy_from_slice(&record.pc.to_le_bytes());
        u32_at(&mut bytes, base + wire::FRAME_LINE_OFFSET, record.line);
        u32_at(&mut bytes, base + wire::FRAME_COLUMN_OFFSET, record.column);
        u32_at(&mut bytes, base + wire::FRAME_NAME_LENGTH_OFFSET, record.name.len() as u32);
        u32_at(&mut bytes, base + wire::FRAME_FILE_LENGTH_OFFSET, record.file.len() as u32);
        bytes.extend_from_slice(record.name);
        bytes.extend_from_slice(record.file);
    }
    let length = bytes.len() as u32;
    u32_at(&mut bytes, wire::LENGTH_OFFSET, length);
    bytes
}
fn packet() -> Vec<u8> {
    packet_of(&[Record { function: 3, flags: SOURCED, pc: 128, line: 42, column: 7, name: b"user::inner", file: b"/project/src/main.rs" }])
}
/// Engine frame 5 at PC 200 with `leaf` inlined into `middle` inlined into
/// it, then engine frame 6, which has no inlined code.
fn inlined_packet() -> Vec<u8> {
    packet_of(&[
        Record { function: 5, flags: SOURCED | wire::FRAME_INLINED, pc: 200, line: 4, column: 5, name: b"leaf", file: b"/project/src/leaf.rs" },
        Record { function: 5, flags: SOURCED | wire::FRAME_INLINED, pc: 200, line: 7, column: 3, name: b"middle", file: b"/project/src/middle.rs" },
        Record { function: 5, flags: SOURCED, pc: 200, line: 10, column: 3, name: b"outer", file: b"/project/src/main.rs" },
        Record { function: 6, flags: SOURCED, pc: 300, line: 20, column: 1, name: b"main", file: b"/project/src/main.rs" },
    ])
}
/// The byte offset of record `index` in a packet.
fn record_offset(bytes: &[u8], index: usize) -> u32 {
    let mut position = wire::HEADER_BYTES as usize;
    for _ in 0..index {
        let length = |at: u32| u32::from_le_bytes(bytes[position + at as usize..position + at as usize + 4].try_into().unwrap()) as usize;
        position += wire::FRAME_HEADER_BYTES as usize + length(wire::FRAME_NAME_LENGTH_OFFSET) + length(wire::FRAME_FILE_LENGTH_OFFSET);
    }
    position as u32
}
#[test]
fn captured_frames_own_their_metadata_after_buffer_reuse() {
    let mut bytes = packet();
    let frame = kandelo::decode_packet(&bytes).unwrap().remove(0);
    bytes.fill(0);
    let frame = frame.clone();
    let [symbol] = &*frame.symbols else { panic!("one function") };
    assert_eq!(&*symbol.name, b"user::inner");
    assert_eq!(&*symbol.filename, b"/project/src/main.rs");
    assert_eq!(symbol.line, Some(42));
    assert_eq!(symbol.column, Some(7));
    assert_eq!(frame.ip().addr(), 128);
    assert!(frame.sp().is_null());
    assert!(frame.module_base_address().is_none());
}
#[test]
fn inlined_records_join_the_engine_frame_that_follows_innermost_first() {
    let frames = kandelo::decode_packet(&inlined_packet()).unwrap();
    assert_eq!(frames.len(), 2);
    let described = |frame: &kandelo::Frame| frame.symbols.iter()
        .map(|symbol| (String::from_utf8(symbol.name.to_vec()).unwrap(), symbol.line.unwrap(), symbol.column.unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(described(&frames[0]), [("leaf".into(), 4, 5), ("middle".into(), 7, 3), ("outer".into(), 10, 3)]);
    assert_eq!(&*frames[0].symbols[1].filename, b"/project/src/middle.rs");
    assert_eq!(frames[0].ip().addr(), 200);
    assert_eq!(described(&frames[1]), [("main".into(), 20, 1)]);
    assert_eq!(frames[1].ip().addr(), 300);
}
#[test]
fn truncated_unknown_and_inconsistent_packets_are_rejected() {
    let valid = packet();
    for length in 0..valid.len() { assert!(kandelo::decode_packet(&valid[..length]).is_none(), "{length}"); }
    for (offset, value) in [
        (0,0), (wire::COUNT_OFFSET,wire::MAX_FRAMES + 1),
        (wire::HEADER_BYTES + wire::FRAME_FLAGS_OFFSET, 0x80000000),
        (wire::HEADER_BYTES + wire::FRAME_NAME_LENGTH_OFFSET,wire::MAX_NAME_BYTES + 1),
        (wire::HEADER_BYTES + wire::FRAME_FILE_LENGTH_OFFSET,0),
    ] {
        let mut invalid = valid.clone(); u32_at(&mut invalid, offset, value);
        assert!(kandelo::decode_packet(&invalid).is_none());
    }
    // A version 1 packet is not a version 2 packet.
    let mut v1 = valid.clone();
    v1[wire::VERSION_OFFSET as usize..wire::VERSION_OFFSET as usize + 2].copy_from_slice(&1u16.to_le_bytes());
    assert!(kandelo::decode_packet(&v1).is_none());
}
#[test]
fn inlined_records_must_share_a_complete_engine_frame() {
    let valid = inlined_packet();
    for length in 0..valid.len() { assert!(kandelo::decode_packet(&valid[..length]).is_none(), "{length}"); }
    let (first, second, own) = (record_offset(&valid, 0), record_offset(&valid, 1), record_offset(&valid, 2));
    for (offset, value) in [
        // The next record is another function or another PC.
        (own, 9),
        (own + wire::FRAME_PC_OFFSET, 201),
        (second, 9),
        // The next record has no PC or no module identity (so no source).
        (own + wire::FRAME_FLAGS_OFFSET, wire::FRAME_HAS_NAME | wire::FRAME_MODULE_KNOWN | wire::FRAME_HAS_SOURCE),
        (own + wire::FRAME_FLAGS_OFFSET, wire::FRAME_HAS_PC | wire::FRAME_HAS_NAME | wire::FRAME_HAS_SOURCE),
        // An inlined record without a source location.
        (first + wire::FRAME_FLAGS_OFFSET, wire::FRAME_HAS_PC | wire::FRAME_HAS_NAME | wire::FRAME_MODULE_KNOWN | wire::FRAME_INLINED),
    ] {
        let mut invalid = valid.clone(); u32_at(&mut invalid, offset, value);
        assert!(kandelo::decode_packet(&invalid).is_none(), "{offset} {value}");
    }
    // The last record cannot be inlined: it has no engine frame to join.
    let dangling = packet_of(&[
        Record { function: 5, flags: SOURCED | wire::FRAME_INLINED, pc: 200, line: 4, column: 5, name: b"leaf", file: b"/project/src/leaf.rs" },
    ]);
    assert!(kandelo::decode_packet(&dangling).is_none());
    // The engine frame's own record places the call into the inlined code.
    let unsourced_own = packet_of(&[
        Record { function: 5, flags: SOURCED | wire::FRAME_INLINED, pc: 200, line: 4, column: 5, name: b"leaf", file: b"/project/src/leaf.rs" },
        Record { function: 5, flags: wire::FRAME_HAS_PC | wire::FRAME_MODULE_KNOWN, pc: 200, line: 0, column: 0, name: b"", file: b"" },
    ]);
    assert!(kandelo::decode_packet(&unsourced_own).is_none());
}
