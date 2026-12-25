//! Decode the address needed for one fetch. The opaque export payload stays on disk.
use super::{DEFERRED_FILE, Key, KifsNamespace, MAX_VALUE_BYTES, PositionedStorage};
use crate::{IoBuffer, sdef};
use wasm_posix_shared::Errno;

const HEADER_BYTES: usize = 48;

pub(crate) struct Descriptor {
    pub reference: u64, // Archive id for a file, declared byte size for an archive.
    pub address: IoBuffer<u8>, // Standalone URI, archive member path, or archive URI.
    pub digest: [u8; 32],
}

struct Header {
    reference: u64,
    path: u32,
    uri: u32,
    payload: u32,
    digest: [u8; 32],
}

impl Header {
    fn decode(bytes: &[u8], archive: bool) -> Result<Self, Errno> {
        let bytes: &[u8; HEADER_BYTES] = bytes
            .get(..HEADER_BYTES)
            .ok_or(Errno::EIO)?
            .try_into()
            .unwrap();
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (reference, path) = if archive {
            (u64::from_le_bytes(bytes[..8].try_into().unwrap()), 0)
        } else {
            (u64::from(word(0)), word(4))
        };
        let uri = word(8);
        let payload = word(12);
        if uri > sdef::MAX_URI_LEN
            || path > sdef::MAX_SOURCE_PATH_LEN
            || payload > sdef::MAX_PAYLOAD_LEN
            || (!archive && ((reference == 0) != (path == 0) || (reference != 0 && uri != 0)))
        {
            return Err(Errno::EIO);
        }
        Ok(Self { reference, path, uri, payload, digest: bytes[16..].try_into().unwrap() })
    }
}

/// A whole descriptor, already assembled from its chunks.
pub(crate) struct AssembledDescriptor<'a> {
    pub reference: u64,
    pub path: &'a [u8],
    pub uri: &'a [u8],
    pub payload: &'a [u8],
    pub digest: [u8; 32],
}

impl<'a> AssembledDescriptor<'a> {
    pub(crate) fn decode(bytes: &'a [u8], archive: bool) -> Result<Self, Errno> {
        let header = Header::decode(bytes, archive)?;
        let (path, rest) = bytes[HEADER_BYTES..]
            .split_at_checked(header.path as usize)
            .ok_or(Errno::EIO)?;
        let (uri, payload) = rest.split_at_checked(header.uri as usize).ok_or(Errno::EIO)?;
        if payload.len() != header.payload as usize {
            return Err(Errno::EIO);
        }
        Ok(Self { reference: header.reference, path, uri, payload, digest: header.digest })
    }
}

impl<S: PositionedStorage> KifsNamespace<S> {
    pub(crate) fn deferred_file(&mut self, inode: u64) -> Result<Option<Descriptor>, Errno> {
        self.export_deferred_file(inode, false).map(|file| file.map(|(description, _)| description))
    }

    pub(crate) fn export_deferred_file(
        &mut self, inode: u64, include_payload: bool,
    ) -> Result<Option<(Descriptor, IoBuffer<u8>)>, Errno> {
        self.descriptor(
            |chunk| Key::Attribute {
                inode,
                kind: DEFERRED_FILE,
                chunk,
            },
            false,
            include_payload,
        )
    }

    pub(crate) fn archive(&mut self, id: u32) -> Result<Descriptor, Errno> {
        self.export_archive(id, false).map(|(description, _)| description)
    }

    pub(crate) fn export_archive(
        &mut self, id: u32, include_payload: bool,
    ) -> Result<(Descriptor, IoBuffer<u8>), Errno> {
        self.descriptor(|chunk| Key::Archive { id, chunk }, true, include_payload)?
            .ok_or(Errno::EIO)
    }

    fn descriptor(
        &mut self,
        key: impl Fn(u32) -> Key<'static>,
        archive: bool,
        include_payload: bool,
    ) -> Result<Option<(Descriptor, IoBuffer<u8>)>, Errno> {
        let mut page = [0; MAX_VALUE_BYTES];
        let Some(first) = self.volume.lookup(key(0), &mut page)? else {
            return Ok(None);
        };
        let Header { reference, path, uri, payload, digest } = Header::decode(&page[..first], archive)?;
        let mut address = IoBuffer::try_filled((path + uri) as usize, 0)?;
        let end = HEADER_BYTES + address.len();
        let total = end + payload as usize;
        let mut payload = IoBuffer::try_filled(if include_payload { payload as usize } else { 0 }, 0)?;
        // Validate the framing before exposing an address. Consume opaque chunks
        // one at a time, including the last chunk when the address ends earlier.
        for chunk in 0..total.div_ceil(MAX_VALUE_BYTES) {
            let start = chunk * MAX_VALUE_BYTES;
            let length = if chunk == 0 {
                first
            } else {
                self.volume
                    .lookup(key(chunk as u32), &mut page)?
                    .ok_or(Errno::EIO)?
            };
            if length != MAX_VALUE_BYTES.min(total - start) {
                return Err(Errno::EIO);
            }
            let from = start.max(HEADER_BYTES);
            let to = (start + length).min(end);
            if from < to {
                address[from - HEADER_BYTES..to - HEADER_BYTES]
                    .copy_from_slice(&page[from - start..to - start]);
            }
            if include_payload && start + length > end {
                let from = start.max(end);
                payload[from - end..start + length - end]
                    .copy_from_slice(&page[from - start..length]);
            }
        }
        Ok(Some((Descriptor {
            reference,
            address,
            digest,
        }, payload)))
    }
}
