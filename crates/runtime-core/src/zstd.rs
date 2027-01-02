//! Zstandard data, unpacked with `ruzstd`.
//!
//! An allocation in `ruzstd` cannot fail: without memory it panics, which
//! would end the computer. So nothing of it runs before the kernel has made
//! sure that there is room for all that it can ask for. Nobody takes that room
//! in between: each entry into the kernel holds the kernel lock, and the kernel
//! asks after `ruzstd` has read from a source, which can allocate too.

use alloc::vec::Vec;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder, errors::FrameDecoderError};
use ruzstd::io::{Error, ErrorKind, Read};
use wasm_posix_shared::Errno;

// A positioned rootfs can retain two archive readers. Bound each reader's
// history independently of the member's declared size.
const WINDOW_BYTES: usize = 8 * 1024 * 1024;
/// The most that a block holds, packed or unpacked.
const BLOCK_BYTES: usize = 128 * 1024;
/// The most that one read asks for.
const READ_BYTES: usize = BLOCK_BYTES;
/// What the output buffer of `ruzstd` has beyond a power of two. It is also the
/// room that a valid frame needs there beyond its window: what the last read
/// left, and one block.
const SPARE_BYTES: usize = READ_BYTES + BLOCK_BYTES;
/// More than the tables of a decoder and the allocator's own bytes.
const TABLE_BYTES: usize = 128 * 1024;
const PAGE_BYTES: u64 = 64 * 1024;

/// Whether the kernel's decoder accepts the window `frame` declares. Image
/// builders check this before recording a download: the kernel would refuse
/// the frame only when a program first reads it.
pub fn accepts_window(frame: &[u8]) -> bool {
    // This allocates only small tables.
    Decoder::new().frame.init(frame).is_ok()
}

/// Make sure that `bytes` can be allocated, in any number of pieces.
///
/// The kernel's memory never shrinks, so it does not grow for this question. If
/// the engine then refuses to grow it, although its limit is not reached, the
/// allocation in `ruzstd` traps, and the computer ends.
fn need_room(bytes: usize) -> Result<(), Errno> {
    let most = crate::computer_start::kernel_pages() as u64 * PAGE_BYTES;
    // An eighth more, for what is left over where the memory grows.
    if most.saturating_sub(crate::computer_request::kernel_memory()) > (bytes + bytes / 8) as u64 {
        return Ok(());
    }
    Vec::<u8>::new().try_reserve_exact(bytes).map_err(|_| Errno::ENOMEM)
}

/// The size of the output buffer of `ruzstd` when it grows to hold `bytes`
/// (`RingBuffer::reserve_amortized`).
fn output_buffer(bytes: usize) -> usize {
    if bytes <= SPARE_BYTES {
        bytes.next_power_of_two() + 1
    } else {
        (bytes - SPARE_BYTES).next_power_of_two() + SPARE_BYTES + 1
    }
}

/// The most that `ruzstd` allocates for a compressed block once it has read its
/// `packed` bytes: the sum of all it asks for, so that it does not matter where
/// the allocator puts each piece. Most of it is for damaged blocks, which
/// `ruzstd` refuses only after it has unpacked too much.
fn block_room(packed: usize, buffer: usize, window: usize) -> usize {
    // A literal has at least one bit, or is one byte repeated up to 2^20 times.
    let literals = (32 * packed + 4 * BLOCK_BYTES).max(2 << 20);
    // The format allows 98,047 sequences, of 12 bytes here.
    let sequences = 2 * 98_047 * 12;
    // A table can list 12 symbols per byte, 4 bytes each. Its buffer doubles
    // until they fit, and the error message holds a copy.
    let table = 20 * (12 * packed + 256);
    // The size of a block is checked after each sequence and not after the
    // last literals.
    let longest = window + READ_BYTES + BLOCK_BYTES + (1 << 20) + 1;
    let (mut size, mut output) = (buffer, 0);
    while size < longest {
        size = output_buffer(size + 1);
        output += size;
    }
    table.max(literals + sequences + output) + TABLE_BYTES
}

/// The input of `ruzstd` while it unpacks one block. It asks for room between
/// the last byte that `ruzstd` reads and the first that it unpacks, because the
/// source can allocate too.
struct Block<'a> {
    /// `dyn`, so that the kernel contains the code of `ruzstd` only once.
    input: &'a mut dyn Read,
    header: u32,
    /// How many bytes of a compressed block are still to come.
    missing: usize,
    read: usize,
    buffer: usize,
    window: usize,
    no_room: bool,
}

impl Read for Block<'_> {
    fn read(&mut self, output: &mut [u8]) -> Result<usize, Error> {
        const HEADER_BYTES: usize = 3;
        const COMPRESSED: u32 = 2;
        let count = self.input.read(output)?;
        let room = if self.read < HEADER_BYTES {
            // `ruzstd` reads the header by itself.
            for (at, byte) in output[..count].iter().enumerate() {
                self.header |= u32::from(*byte) << (8 * (self.read + at));
            }
            self.read += count;
            // Blocks of other kinds go into the output buffer, which has room
            // for them.
            if self.read < HEADER_BYTES || self.header >> 1 & 3 != COMPRESSED {
                return Ok(count);
            }
            self.missing = (self.header >> 3) as usize;
            // `ruzstd` puts the packed bytes into a buffer of their own.
            2 * BLOCK_BYTES
        } else if self.missing > 0 {
            self.missing -= count;
            if self.missing > 0 {
                return Ok(count);
            }
            block_room((self.header >> 3) as usize, self.buffer, self.window)
        } else {
            return Ok(count);
        };
        self.no_room = need_room(room).is_err();
        if self.no_room { Err(ErrorKind::Other.into()) } else { Ok(count) }
    }
}

/// The header of a frame, kept while `ruzstd` reads it.
struct Header<'a> {
    input: &'a mut dyn Read,
    bytes: [u8; 18],
    length: usize,
    no_room: bool,
}

impl Read for Header<'_> {
    fn read(&mut self, output: &mut [u8]) -> Result<usize, Error> {
        let count = self.input.read(output)?;
        let kept = self.length + count;
        // The longest header that the format allows fits.
        self.bytes[self.length..kept].copy_from_slice(&output[..count]);
        self.length = kept;
        // For the tables, when the window is empty. See `Decoder::start`.
        self.no_room = need_room(TABLE_BYTES).is_err();
        if self.no_room { Err(ErrorKind::Other.into()) } else { Ok(count) }
    }
}

pub(crate) struct Decoder {
    frame: FrameDecoder,
    started: bool,
    window: usize,
    /// The size of the output buffer in `frame`.
    buffer: usize,
}

impl Decoder {
    pub(crate) fn new() -> Self {
        let mut frame = FrameDecoder::new();
        frame.set_max_window_size(WINDOW_BYTES as u64);
        Self {
            frame,
            started: false,
            window: 0,
            buffer: 0,
        }
    }

    pub(crate) fn rewind(&mut self) {
        self.started = false;
    }

    fn start(&mut self, input: &mut dyn Read) -> Result<(), Errno> {
        // `ruzstd` names the window only when it refuses it, and it does that
        // before it allocates. It takes an empty window.
        let mut header = Header { input, bytes: [0; 18], length: 0, no_room: false };
        self.frame.set_max_window_size(0);
        let window = match self.frame.init(&mut header) {
            Err(_) if header.no_room => return Err(Errno::ENOMEM),
            Ok(()) => 0,
            Err(FrameDecoderError::WindowSizeTooBig { requested, .. }) => requested,
            Err(_) => return Err(Errno::EIO),
        };
        self.window = usize::try_from(window).ok().filter(|window| *window <= WINDOW_BYTES).ok_or(Errno::EIO)?;
        self.frame.set_max_window_size((WINDOW_BYTES + SPARE_BYTES) as u64);

        // Make the output buffer large enough for the whole frame, by starting
        // an empty frame with a larger window. `ruzstd` allocates the window of
        // a frame only from the second frame on; the first would let its buffer
        // grow in steps, with the old and the new one in memory.
        let wanted = self.window + SPARE_BYTES;
        if self.buffer < output_buffer(wanted) {
            need_room(output_buffer(wanted) + TABLE_BYTES)?;
            let mut empty = *b"\x28\xb5\x2f\xfd\xa0size";
            empty[5..].copy_from_slice(&(wanted as u32).to_le_bytes());
            for _ in 0..2 {
                self.frame.init(empty.as_slice()).map_err(|_| Errno::EIO)?;
            }
            self.buffer = output_buffer(wanted);
        }
        self.frame.init(&header.bytes[..header.length]).map_err(|_| Errno::EIO)?;
        self.started = true;
        Ok(())
    }

    /// After an error, `input` is in the middle of the frame. Start again from
    /// its beginning, with another decoder.
    pub(crate) fn read(&mut self, mut input: impl Read, output: &mut [u8]) -> Result<usize, Errno> {
        if !self.started {
            self.start(&mut input)?;
        }
        let wanted = output.len().min(READ_BYTES);
        while self.frame.can_collect() < wanted && !self.frame.is_finished() {
            let (buffer, window) = (self.buffer, self.window);
            let mut block = Block { input: &mut input, header: 0, missing: 0, read: 0, buffer, window, no_room: false };
            let result = self.frame.decode_blocks(&mut block, BlockDecodingStrategy::UptoBlocks(1));
            let no_room = block.no_room;
            result.map_err(|_| if no_room { Errno::ENOMEM } else { Errno::EIO })?;
        }
        self.frame.read(&mut output[..wanted]).map_err(|_| Errno::EIO)
    }

    pub(crate) fn finished(&self, compressed_size: u64, size: u64) -> Result<bool, Errno> {
        if !self.started || !self.frame.is_finished() || self.frame.can_collect() != 0 {
            return Ok(false);
        }
        let declared = self.frame.content_size();
        if self.frame.bytes_read_from_source() != compressed_size
            || (declared != 0 && declared != size)
            || self
                .frame
                .get_checksum_from_data()
                .is_some_and(|checksum| self.frame.get_calculated_checksum() != Some(checksum))
        {
            return Err(Errno::EIO);
        }
        Ok(true)
    }
}

pub(crate) fn decompress(input: &[u8], size: usize) -> Result<Vec<u8>, Errno> {
    let compressed_size = input.len() as u64;
    let mut input = input;
    let mut output = Vec::new();
    let mut decoder = Decoder::new();
    let mut chunk = [0; 64 * 1024];
    while output.len() < size {
        let wanted = (size - output.len()).min(chunk.len());
        let count = decoder.read(&mut input, &mut chunk[..wanted])?;
        if count != wanted {
            return Err(Errno::EIO);
        }
        output.try_reserve(count).map_err(|_| Errno::ENOMEM)?;
        output.extend_from_slice(&chunk[..count]);
    }
    // Demand the end of the frame and reject any excess output or input.
    if decoder.read(&mut input, &mut [0])? != 0
        || !decoder.finished(compressed_size, size as u64)?
    {
        return Err(Errno::EIO);
    }
    Ok(output)
}
