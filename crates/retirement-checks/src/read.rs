//! Reading a program a window at a time.
use alloc::vec::Vec;
use anyhow::{Context, Result, ensure};

/// Where the program's bytes come from.
pub trait Source {
    /// The program's length in bytes.
    fn len(&self) -> usize;
    /// Fill `out` with the program's bytes from `offset`.
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<()>;
}

impl Source for [u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<()> {
        let bytes = offset
            .checked_add(out.len())
            .and_then(|end| self.get(offset..end))
            .context("read past the end of the program")?;
        out.copy_from_slice(bytes);
        Ok(())
    }
}

/// Bytes read from the source at a time. A function body or a section this
/// crate decodes that is longer is read whole.
const WINDOW: usize = 1 << 20;

/// The part of the program held in memory.
pub(crate) struct Window<'s, S: ?Sized> {
    source: &'s S,
    buffer: Vec<u8>,
    /// Program offset of `buffer[0]`.
    start: usize,
}

impl<'s, S: Source + ?Sized> Window<'s, S> {
    pub(crate) fn new(source: &'s S) -> Self {
        Window {
            source,
            buffer: Vec::new(),
            start: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.source.len()
    }

    /// The program's bytes `offset..offset + length`.
    pub(crate) fn get(&mut self, offset: usize, length: usize) -> Result<&[u8]> {
        let end = offset.checked_add(length).context("offset overflow")?;
        ensure!(end <= self.len(), "the module is truncated");
        if offset < self.start || end > self.start + self.buffer.len() {
            let size = length.max(WINDOW).min(self.len() - offset);
            self.buffer.resize(size, 0);
            // A failed read leaves no window, not one with other bytes.
            self.start = usize::MAX;
            self.source.read(offset, &mut self.buffer)?;
            self.start = offset;
        }
        let at = offset - self.start;
        Ok(&self.buffer[at..at + length])
    }

    /// The unsigned 32-bit LEB128 at `offset`, and the offset after it.
    pub(crate) fn leb(&mut self, offset: usize) -> Result<(u32, usize)> {
        let room = self.len().saturating_sub(offset).min(5);
        let bytes = self.get(offset, room)?;
        let (value, length) = leb(bytes)?;
        Ok((value, offset + length))
    }
}

/// The unsigned 32-bit LEB128 at the start of `bytes`, and its length.
pub(crate) fn leb(bytes: &[u8]) -> Result<(u32, usize)> {
    let mut value = 0u64;
    for (index, &byte) in bytes.iter().take(5).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((
                u32::try_from(value)
                    .ok()
                    .context("an integer is too large")?,
                index + 1,
            ));
        }
    }
    anyhow::bail!("an integer is malformed")
}
