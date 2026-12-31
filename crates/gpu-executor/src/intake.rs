//! The submissions on their way in.
//!
//! The kernel worker forwards the kernel's records as a stream of bytes, in
//! chunks that fit the 64 KiB device ring. A record can be up to the kernel
//! outbox's 256 KiB, so its boundaries are found here, from its own counts. The
//! shell then copies the bytes of a submit's command stream out of the group's
//! backing, at the extents its record names: the only read of those bytes.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::ops::Range;

use wasm_posix_shared::kgpu::{
    Completion, CompletionKind, Extent, RecordError, SubmissionKind, decode_submission,
};

/// The most a record can be: the kernel outbox (`runtime_core::dri::kgpu`).
pub const RECORD_BYTES: usize = 256 * 1024;

#[derive(Debug, Default)]
pub struct Intake {
    bytes: Vec<u8>,
    /// Where the bytes not yet handled begin.
    start: usize,
    /// The record `next` found, which `take` hands over.
    record: Option<Range<usize>>,
    /// Contexts created and not destroyed. Only these can join `lost`, so a loss
    /// reported after a context's destroy leaves no entry behind.
    live: BTreeSet<u32>,
    /// Contexts the executor has reported lost and not yet seen destroyed.
    lost: BTreeSet<u32>,
}

impl Intake {
    pub const fn new() -> Self {
        Self { bytes: Vec::new(), start: 0, record: None, live: BTreeSet::new(), lost: BTreeSet::new() }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        if self.start != 0 {
            self.bytes.drain(..self.start);
            self.start = 0;
        }
        self.record = None;
        self.bytes.extend_from_slice(chunk);
    }

    /// Find the next whole record and return the extents of its command stream, or
    /// `None` until more bytes come. A lost context's records have none: the kernel
    /// has released its pins, so those frames may be another program's (R16).
    pub fn next(&mut self) -> Result<Option<Vec<Extent>>, RecordError> {
        let pending = &self.bytes[self.start..];
        let view = match decode_submission(pending) {
            Ok(view) => view,
            Err(RecordError::Truncated) if pending.len() < RECORD_BYTES => return Ok(None),
            Err(error) => return Err(error),
        };
        let context = view.header.context;
        let extents = if self.lost.contains(&context) {
            Vec::new()
        } else {
            (0..view.stream_extent_count()).filter_map(|i| view.stream_extent(i)).collect()
        };
        match view.header.kind {
            SubmissionKind::ContextCreate | SubmissionKind::ContextRestore => {
                self.live.insert(context);
            }
            SubmissionKind::ContextDestroy => {
                self.live.remove(&context);
                self.lost.remove(&context);
            }
            _ => {}
        }
        self.record = Some(self.start..self.start + view.encoded_len);
        self.start += view.encoded_len;
        Ok(Some(extents))
    }

    /// The record `next` found.
    pub fn record(&self) -> Option<&[u8]> {
        self.record.clone().map(|range| &self.bytes[range])
    }

    /// Note what the executor answered.
    pub fn note(&mut self, answers: &[Completion]) {
        for answer in answers {
            if answer.kind == CompletionKind::ContextLost && self.live.contains(&answer.context) {
                self.lost.insert(answer.context);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_posix_shared::kgpu::{BufferSpec, KGPU_ACCESS_READ, SubmissionHeader, encode_submission};

    fn record(kind: SubmissionKind, context: u32, seqno: u64, buffers: usize, payload: &[u8]) -> Vec<u8> {
        let stream = [Extent { offset: 0x1000 * seqno, len: 64, pad: 0 }, Extent { offset: 0x9000, len: 8, pad: 0 }];
        let stream = if kind == SubmissionKind::Submit { &stream[..] } else { &[] };
        let extents = vec![Extent { offset: 0, len: 4, pad: 0 }; 300];
        let specs = vec![BufferSpec { access: KGPU_ACCESS_READ, bo: 0, extents: &extents }; buffers];
        let mut bytes = vec![0; 1 << 20];
        let len = encode_submission(&mut bytes, &SubmissionHeader { kind, context, seqno }, stream, &specs, payload).unwrap();
        bytes.truncate(len);
        bytes
    }

    #[test]
    fn records_come_whole_however_the_stream_is_cut() {
        let records = [
            record(SubmissionKind::ContextCreate, 1, 0, 0, &[]),
            record(SubmissionKind::Submit, 1, 1, 0, &[]),
            record(SubmissionKind::Submit, 1, 2, 40, &[]),
            record(SubmissionKind::Submit, 1, 3, 3, &[]),
        ];
        let stream = records.concat();
        for chunk in [1000, 4096, 65_532, stream.len()] {
            let mut intake = Intake::new();
            let mut seen = Vec::new();
            for bytes in stream.chunks(chunk) {
                intake.push(bytes);
                while let Some(extents) = intake.next().unwrap() {
                    seen.push((intake.record().unwrap().to_vec(), extents.len()));
                }
            }
            assert_eq!(seen.len(), 4, "chunks of {chunk}");
            for ((got, extents), (want, n)) in seen.iter().zip(records.iter().zip([0, 2, 2, 2])) {
                assert!(got == want && *extents == n);
            }
        }
    }

    #[test]
    fn a_record_can_come_byte_by_byte() {
        // A payload is padded to 4 bytes, which belong to the record.
        let records = [record(SubmissionKind::Submit, 1, 1, 1, &[])[..].to_vec(),
            record(SubmissionKind::BoCreate, 0, 0, 0, &[7; 6]), record(SubmissionKind::ContextDestroy, 1, 0, 0, &[])];
        let mut intake = Intake::new();
        let mut seen = Vec::new();
        for byte in records.concat() {
            intake.push(&[byte]);
            while intake.next().unwrap().is_some() {
                seen.push(intake.record().unwrap().to_vec());
            }
        }
        assert_eq!(seen, records);
    }

    #[test]
    fn a_record_of_impossible_counts_is_refused() {
        let mut bytes = record(SubmissionKind::Submit, 1, 1, 0, &[]);
        bytes[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut intake = Intake::new();
        intake.push(&bytes);
        assert_eq!(intake.next(), Err(RecordError::TooMany));
    }

    #[test]
    fn a_lost_contexts_stream_is_not_read() {
        let mut intake = Intake::new();
        intake.push(&record(SubmissionKind::ContextRestore, 1, 0, 0, &[]));
        intake.push(&record(SubmissionKind::ContextCreate, 2, 0, 0, &[]));
        assert!(intake.next().unwrap().is_some() && intake.next().unwrap().is_some());
        let loss = |context| Completion { kind: CompletionKind::ContextLost, context, seqno: 1, status: -5, aux: 0, time_us: 0 };
        // 3 was never created, or is destroyed already.
        intake.note(&[loss(1), loss(3)]);
        intake.push(&record(SubmissionKind::Submit, 1, 1, 0, &[]));
        intake.push(&record(SubmissionKind::Submit, 2, 2, 0, &[]));
        assert_eq!(intake.next().unwrap().unwrap().len(), 0);
        assert_eq!(intake.next().unwrap().unwrap().len(), 2);
        intake.push(&record(SubmissionKind::ContextDestroy, 1, 0, 0, &[]));
        intake.next().unwrap();
        assert!(intake.lost.is_empty() && intake.live.len() == 1);
    }
}
