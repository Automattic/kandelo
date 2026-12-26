use alloc::vec::Vec;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use ruzstd::io::Read;
use wasm_posix_shared::Errno;

// A positioned rootfs can retain two archive readers. Bound each reader's
// history independently of the member's declared size.
const WINDOW_BYTES: u64 = 8 * 1024 * 1024;

/// Whether the kernel's decoder accepts the window `frame` declares. Image
/// builders check this before recording a download: the kernel would refuse
/// the frame only when a program first reads it.
pub fn accepts_window(frame: &[u8]) -> bool {
    Decoder::new().frame.init(frame).is_ok()
}

pub(crate) struct Decoder {
    frame: FrameDecoder,
    started: bool,
}

impl Decoder {
    pub(crate) fn new() -> Self {
        let mut frame = FrameDecoder::new();
        frame.set_max_window_size(WINDOW_BYTES);
        Self {
            frame,
            started: false,
        }
    }

    pub(crate) fn rewind(&mut self) {
        self.started = false;
    }

    pub(crate) fn read(&mut self, mut input: impl Read, output: &mut [u8]) -> Result<usize, Errno> {
        if !self.started {
            self.frame.init(&mut input).map_err(|_| Errno::EIO)?;
            self.started = true;
        }
        while self.frame.can_collect() < output.len() && !self.frame.is_finished() {
            self.frame
                .decode_blocks(&mut input, BlockDecodingStrategy::UptoBlocks(1))
                .map_err(|_| Errno::EIO)?;
        }
        self.frame.read(output).map_err(|_| Errno::EIO)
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
