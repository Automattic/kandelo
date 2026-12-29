//! Where the bytes of a file that is not in the image come from.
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

    /// Split the descriptor into records, the inverse of [`Self::decode`].
    pub(crate) fn encode<'k>(
        &self,
        archive: bool,
        key: impl Fn(u32) -> Key<'k>,
        visit: &mut impl FnMut(Key<'k>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let length = |bytes: &[u8]| {
            u32::try_from(bytes.len()).map(u32::to_le_bytes).map_err(|_| Errno::EFBIG)
        };
        let mut owner = self.reference.to_le_bytes();
        if !archive {
            owner[4..].copy_from_slice(&length(self.path)?);
        }
        let segments: [&[u8]; 7] = [
            &owner,
            &length(self.uri)?,
            &length(self.payload)?,
            &self.digest,
            self.path,
            self.uri,
            self.payload,
        ];
        visit_stream(visit, key, &segments)
    }
}

/// Split one long value into the records that hold it.
pub(crate) fn visit_stream<'k>(
    visit: &mut impl FnMut(Key<'k>, &[u8]) -> Result<(), Errno>,
    key: impl Fn(u32) -> Key<'k>,
    segments: &[&[u8]],
) -> Result<(), Errno> {
    let mut chunk = 0u32;
    let mut buffer = [0; MAX_VALUE_BYTES];
    let mut length = 0;
    for mut segment in segments.iter().copied() {
        while !segment.is_empty() {
            let count = (buffer.len() - length).min(segment.len());
            buffer[length..length + count].copy_from_slice(&segment[..count]);
            segment = &segment[count..];
            length += count;
            if length == buffer.len() {
                visit(key(chunk), &buffer)?;
                chunk = chunk.checked_add(1).ok_or(Errno::EFBIG)?;
                length = 0;
            }
        }
    }
    if length != 0 {
        visit(key(chunk), &buffer[..length])?;
    }
    Ok(())
}

fn file_key(inode: u64) -> impl Fn(u32) -> Key<'static> {
    move |chunk| Key::Attribute { inode, kind: DEFERRED_FILE, chunk }
}

impl<S: PositionedStorage> KifsNamespace<S> {
    pub(crate) fn deferred_file(&mut self, inode: u64) -> Result<Option<Descriptor>, Errno> {
        if inode >= self.volume.first_made {
            return Ok(None);
        }
        let file = self.descriptor(file_key(inode), false, false)?;
        Ok(file.map(|(description, _)| description))
    }

    pub(crate) fn deferred_file_and_payload(
        &mut self,
        inode: u64,
    ) -> Result<Option<(Descriptor, IoBuffer<u8>)>, Errno> {
        self.descriptor(file_key(inode), false, true)
    }

    /// Every address that the volume names, with the size it gives.
    pub(crate) fn addresses(&mut self) -> Result<IoBuffer<(IoBuffer<u8>, u64)>, Errno> {
        let (mut files, mut archives) = (IoBuffer::new(), IoBuffer::new());
        self.volume.visit_range(&[4], &[6], |key, _| {
            match key {
                Key::Attribute { inode, kind: DEFERRED_FILE, chunk: 0 } => files.try_push(inode)?,
                Key::Archive { id, chunk: 0 } => archives.try_push(id)?,
                _ => {}
            }
            Ok(true)
        })?;
        let mut addresses = IoBuffer::new();
        for &inode in files.iter() {
            let file = self.deferred_file(inode)?.ok_or(Errno::EIO)?;
            if file.reference == 0 && !file.address.is_empty() {
                let size = self.inode(inode)?.ok_or(Errno::EIO)?.size;
                addresses.try_push((file.address, size))?;
            }
        }
        for &id in archives.iter() {
            let archive = self.archive(id)?;
            if !archive.address.is_empty() {
                addresses.try_push((archive.address, archive.reference))?;
            }
        }
        Ok(addresses)
    }

    pub(crate) fn archive(&mut self, id: u32) -> Result<Descriptor, Errno> {
        self.archive_and_payload(id, false).map(|(description, _)| description)
    }

    pub(crate) fn archive_payload(&mut self, id: u32) -> Result<IoBuffer<u8>, Errno> {
        self.archive_and_payload(id, true).map(|(_, payload)| payload)
    }

    fn archive_and_payload(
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
