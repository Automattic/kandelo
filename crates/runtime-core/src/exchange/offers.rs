//! An offer of files while its bytes arrive
//! (`computer_request_wire::KIND_OFFER_FILES`).

use alloc::vec::Vec;

use wasm_posix_shared::Errno;

use super::batches::{self, Committed};
use super::ids::{self, ExchangeId};
use super::{activation, device, wire};
use crate::IoBuffer;
use crate::computer_request::append_blob;
use crate::process::{HostIO, Process};

pub struct Offer {
    batch: ExchangeId,
    entries: Vec<ExchangeId>,
    /// The part of an entry that is there.
    begun: IoBuffer<u8>,
}

impl Offer {
    pub fn begin(label: &[u8], now_ms: u64) -> Result<Self, Errno> {
        Ok(Self { batch: batches::begin(label, now_ms)?, entries: Vec::new(), begun: IoBuffer::new() })
    }

    /// Take the next bytes, which can begin and end within an entry.
    pub fn take(&mut self, mut bytes: &[u8], now_ms: u64) -> Result<(), Errno> {
        while !bytes.is_empty() {
            let known = self.begun.len();
            let wanted = match self.begun.first_chunk() {
                None => 4,
                Some(length) => 4 + entry_length(*length)?,
            };
            let count = (wanted - known).min(bytes.len());
            self.begun.try_reserve(count)?;
            self.begun.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if let Some(length) = self.begun.first_chunk()
                && self.begun.len() == 4 + entry_length(*length)?
            {
                let entry = wire::decode_entry(&self.begun[4..])?;
                self.entries.push(batches::add_entry(&self.batch, entry, now_ms)?);
                self.begun.clear();
            }
        }
        Ok(())
    }

    /// All bytes are there. Returns the answer.
    pub fn commit(&self, init: &Process, host: &mut dyn HostIO) -> Result<IoBuffer<u8>, Errno> {
        if !self.begun.is_empty() {
            return Err(Errno::EINVAL);
        }
        let can_be_taken = super::is_mounted()
            && (device::consumer_present()
                || activation::mode() == activation::Mode::Off
                || activation::agent_available(init, host));
        if !can_be_taken {
            return Err(Errno::ENXIO);
        }
        let mut answer = IoBuffer::copy_from(&[0])?;
        for id in core::iter::once(&self.batch).chain(&self.entries) {
            append_blob(&mut answer, &ids::format(id))?;
        }
        answer[0] = u8::from(batches::commit(&self.batch)? == Committed::Now);
        Ok(answer)
    }
}

impl Drop for Offer {
    /// Nothing of an offer stays that was not committed.
    fn drop(&mut self) {
        batches::abandon(&self.batch);
    }
}

fn entry_length(bytes: [u8; 4]) -> Result<usize, Errno> {
    match u32::from_le_bytes(bytes) as usize {
        length @ 1..=wire::MAX_ENTRY_BYTES => Ok(length),
        _ => Err(Errno::EINVAL),
    }
}
