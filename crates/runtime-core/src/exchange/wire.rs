//! What crosses the boundary to the owner of the computer: the entries of an
//! offer, and the events ([`wasm_posix_shared::computer_request_wire::exchange`]).

use alloc::vec::Vec;
use wasm_posix_shared::Errno;
use wasm_posix_shared::computer_request_wire::exchange as wire;

use super::activation::{ConsumerState, Failure, Mode};
use super::batches::{EntryKind, MAX_DEPTH, MAX_METADATA_BYTES, NAME_MAX, Notification, Outcome, StagedEntry};
use super::ids;
use crate::IoBuffer;
use crate::computer_request::append_blob;

/// The longest entry: every part of its path and every text has a length.
pub const MAX_ENTRY_BYTES: usize = 1 + 8 + 8 + 8 + 4 + 4 + MAX_DEPTH * (4 + NAME_MAX) + 3 * (4 + MAX_METADATA_BYTES);

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], Errno> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or(Errno::EINVAL)?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Errno> {
        self.take(N)?.try_into().map_err(|_| Errno::EINVAL)
    }

    fn word(&mut self) -> Result<u32, Errno> {
        self.array().map(u32::from_le_bytes)
    }

    fn text(&mut self) -> Result<Vec<u8>, Errno> {
        let length = self.word()? as usize;
        Ok(self.take(length)?.to_vec())
    }

    fn optional(&mut self) -> Result<Option<Vec<u8>>, Errno> {
        self.text().map(|text| (!text.is_empty()).then_some(text))
    }
}

/// Read an entry of an offer. EINVAL if anything is missing or too much.
pub fn decode_entry(bytes: &[u8]) -> Result<StagedEntry, Errno> {
    let mut reader = Reader(bytes);
    let [kind] = reader.array()?;
    let source = reader.array().map(u64::from_le_bytes)?;
    let size = reader.array().map(u64::from_le_bytes)?;
    let milliseconds = reader.array().map(i64::from_le_bytes)?;
    let index = reader.word()?;
    let parts = reader.word()? as usize;
    if parts > MAX_DEPTH {
        return Err(Errno::EINVAL);
    }
    let path = (0..parts).map(|_| reader.text()).collect::<Result<_, _>>()?;
    let kind = match kind {
        wire::ENTRY_FILE => EntryKind::File { source, size },
        wire::ENTRY_DIRECTORY if source == 0 && size == 0 => EntryKind::Directory,
        wire::ENTRY_STREAM if size == 0 => EntryKind::Stream { source },
        _ => return Err(Errno::EINVAL),
    };
    let entry = StagedEntry {
        path,
        kind: Some(kind),
        mime_type: reader.optional()?,
        origin_url: reader.optional()?,
        original_name: reader.optional()?,
        index: Some(index),
        mtime: (milliseconds.div_euclid(1000), milliseconds.rem_euclid(1000) as u32 * 1_000_000),
    };
    if reader.0.is_empty() { Ok(entry) } else { Err(Errno::EINVAL) }
}

/// Add what a [`wire::EVENT_CONSUMER`] says.
pub fn append_consumer(
    out: &mut IoBuffer<u8>,
    (state, mode, failure): (ConsumerState, Mode, Option<Failure>),
) -> Result<(), Errno> {
    let state = match state {
        ConsumerState::Unavailable => wire::CONSUMER_UNAVAILABLE,
        ConsumerState::Idle => wire::CONSUMER_IDLE,
        ConsumerState::Starting => wire::CONSUMER_STARTING,
        ConsumerState::Ready => wire::CONSUMER_READY,
    };
    let (failure, value) = match failure {
        None => (wire::FAILURE_NONE, 0),
        Some(Failure::Exit(status)) => (wire::FAILURE_EXIT, status),
        Some(Failure::Signal(signal)) => (wire::FAILURE_SIGNAL, signal as i32),
        Some(Failure::Errno(errno)) => (wire::FAILURE_ERRNO, errno as i32),
    };
    append(out, &[state, u8::from(mode == Mode::OnDemand), failure])?;
    append(out, &value.to_le_bytes())
}

fn append(out: &mut IoBuffer<u8>, bytes: &[u8]) -> Result<(), Errno> {
    out.try_reserve(bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}

pub fn append_event(out: &mut IoBuffer<u8>, notification: &Notification) -> Result<(), Errno> {
    match notification {
        Notification::Committed { batch } => {
            append(out, &[wire::EVENT_COMMITTED])?;
            append_blob(out, &ids::format(batch))
        }
        Notification::Settled { batch, outcome, status } => {
            append(out, &[wire::EVENT_SETTLED])?;
            append_blob(out, &ids::format(batch))?;
            append(out, &[match outcome {
                Outcome::Removed => wire::SETTLED_REMOVED,
                Outcome::Discarded => wire::SETTLED_DISCARDED,
                Outcome::Cancelled => wire::SETTLED_CANCELLED,
            }])?;
            append_blob(out, status)
        }
        Notification::Status { batch, status } => {
            append(out, &[wire::EVENT_STATUS])?;
            append_blob(out, &ids::format(batch))?;
            append_blob(out, status)
        }
        Notification::SourceReleased { source } => {
            append(out, &[wire::EVENT_SOURCE_RELEASED])?;
            append(out, &source.to_le_bytes())
        }
        Notification::OutputPublished { output, stream, name, size, mime_type, derived_from } => {
            append(out, &[wire::EVENT_OUTPUT_PUBLISHED])?;
            append_blob(out, &ids::format(output))?;
            append(out, &[u8::from(*stream)])?;
            append(out, &size.to_le_bytes())?;
            append_blob(out, name)?;
            append_blob(out, mime_type.as_deref().unwrap_or(b""))?;
            append(out, &(derived_from.len() as u32).to_le_bytes())?;
            derived_from.iter().try_for_each(|id| append_blob(out, &ids::format(id)))
        }
        Notification::OutputWithdrawn { output } => {
            append(out, &[wire::EVENT_OUTPUT_WITHDRAWN])?;
            append_blob(out, &ids::format(output))
        }
        Notification::ConsumerState { state, mode, failure } => {
            append(out, &[wire::EVENT_CONSUMER])?;
            append_consumer(out, (*state, *mode, *failure))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An entry as a page writes it.
    pub(crate) fn entry(kind: u8, path: &[&[u8]], source: u64, size: u64, mime: &[u8]) -> Vec<u8> {
        let mut out = alloc::vec![kind];
        out.extend_from_slice(&source.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(-1_500_i64).to_le_bytes());
        out.extend_from_slice(&7u32.to_le_bytes());
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        for text in path.iter().copied().chain([mime, b"", b""]) {
            out.extend_from_slice(&(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text);
        }
        out
    }

    #[test]
    fn an_entry_is_read_whole_or_refused() {
        let file = entry(wire::ENTRY_FILE, &[b"dir", b"a.txt"], 42, 9, b"text/plain");
        let read = decode_entry(&file).unwrap();
        assert_eq!(read.path, [b"dir".to_vec(), b"a.txt".to_vec()]);
        assert_eq!(read.kind, Some(EntryKind::File { source: 42, size: 9 }));
        assert_eq!(read.mime_type.as_deref(), Some(&b"text/plain"[..]));
        assert_eq!((read.origin_url, read.original_name, read.index), (None, None, Some(7)));
        assert_eq!(read.mtime, (-2, 500_000_000), "1.5 seconds before 1970");
        for end in 0..file.len() {
            assert_eq!(decode_entry(&file[..end]).unwrap_err(), Errno::EINVAL, "{end} bytes");
        }
        assert_eq!(decode_entry(&[&file[..], b"x"].concat()).unwrap_err(), Errno::EINVAL);

        let stream = decode_entry(&entry(wire::ENTRY_STREAM, &[b"feed"], 7, 0, b"")).unwrap();
        assert_eq!(stream.kind, Some(EntryKind::Stream { source: 7 }));
        for wrong in [
            entry(9, &[b"x"], 1, 1, b""),
            entry(wire::ENTRY_STREAM, &[b"x"], 1, 1, b""),
            entry(wire::ENTRY_DIRECTORY, &[b"x"], 1, 0, b""),
            entry(wire::ENTRY_FILE, &[&b"x"[..]; MAX_DEPTH + 1], 1, 1, b""),
        ] {
            assert_eq!(decode_entry(&wrong).unwrap_err(), Errno::EINVAL);
        }
    }

    #[test]
    fn a_damaged_entry_is_refused_and_never_read_past_its_end() {
        let file = entry(wire::ENTRY_FILE, &[b"dir", b"a.txt"], 42, 9, b"text/plain");
        for at in 0..file.len() {
            for value in [0, 1, 0x7f, 0xff] {
                let mut damaged = file.clone();
                damaged[at] = value;
                // Whatever it says now, reading it must end.
                let _ = decode_entry(&damaged);
            }
        }
    }

    #[test]
    fn events_have_their_layout() {
        let id = [7; 16];
        let text = ids::format(&id);
        let mut out = IoBuffer::new();
        append_event(&mut out, &Notification::Settled { batch: id, outcome: Outcome::Discarded, status: b"half".to_vec() }).unwrap();
        append_event(&mut out, &Notification::ConsumerState {
            state: ConsumerState::Starting, mode: Mode::OnDemand, failure: Some(Failure::Exit(-3)),
        }).unwrap();
        let mut expected = alloc::vec![2, 36, 0, 0, 0];
        expected.extend_from_slice(&text);
        expected.extend_from_slice(&[2, 4, 0, 0, 0]);
        expected.extend_from_slice(b"half");
        expected.extend_from_slice(&[7, 3, 1, 1, 0xfd, 0xff, 0xff, 0xff]);
        assert_eq!(&out[..], &expected[..]);
    }
}
