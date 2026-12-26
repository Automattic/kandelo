//! The two records that name the generation of a saved computer.
//!
//! A new generation is written and flushed first. Then one record changes and
//! is flushed, then the other. A start that finds them different takes the
//! later one and repairs the other.
use alloc::boxed::Box;
use wasm_posix_shared::Errno;

use super::Refusal;
use super::files::{DiskHost, File, Files};
use crate::overlay_activation::{ActivationRecord, RECORD_BYTES, next_activation, select_activation};
use crate::positioned_storage::PositionedStorage;

const NAMES: [&str; 2] = ["activation0", "activation1"];

pub(super) struct Controls<H: DiskHost> {
    files: Files<H>,
    copies: [Copy<H>; 2],
    current: Option<ActivationRecord>,
    /// Both files hold `current` and are flushed.
    settled: bool,
}

struct Copy<H: DiskHost> {
    file: Option<File<H>>,
    record: Option<ActivationRecord>,
}

impl<H: DiskHost> Controls<H> {
    /// `NoGeneration` when the records cannot prove which generation is the latest.
    pub(super) async fn open(files: &Files<H>) -> Result<Self, Refusal> {
        let mut invalid = false;
        let mut copies = [Copy { file: None, record: None }, Copy { file: None, record: None }];
        for (copy, name) in copies.iter_mut().zip(NAMES) {
            copy.file = files.open(name).await?;
            let Some(file) = &mut copy.file else { continue };
            if file.len()? == 0 { continue; }
            copy.record = file.read_whole::<RECORD_BYTES>()?.and_then(|bytes| ActivationRecord::decode(&bytes).ok());
            invalid |= copy.record.is_none();
        }
        let current = select_activation(copies[0].record.clone(), copies[1].record.clone(), invalid)
            .map_err(|_| Refusal::NoGeneration)?;
        Ok(Self { files: files.clone(), copies, current, settled: false })
    }

    /// Remove the records of a disk that was never finished.
    pub(super) async fn forget(files: &Files<H>) -> Result<(), Errno> {
        for name in NAMES {
            files.remove(name).await?;
        }
        Ok(())
    }

    pub(super) fn current(&self) -> Option<&ActivationRecord> {
        self.current.as_ref()
    }

    /// Create what is missing and repair a stale record.
    pub(super) async fn prepare(&mut self) -> Result<(), Refusal> {
        for (copy, name) in self.copies.iter_mut().zip(NAMES) {
            if copy.file.is_none() {
                copy.file = Some(self.files.create(name).await?);
            }
        }
        if self.current.is_some() && !self.settled {
            self.write()?;
        }
        Ok(())
    }

    pub(super) fn next(&self, identity: ActivationRecord) -> Result<ActivationRecord, Refusal> {
        next_activation(self.current.as_ref(), identity).map_err(|_| Refusal::NoGeneration)
    }

    /// Name `record`, which [`Self::next`] made. After an error either record
    /// may be in force.
    pub(super) fn publish(&mut self, record: ActivationRecord) -> Result<(), Errno> {
        self.current = Some(record);
        self.settled = false;
        self.write()
    }

    fn write(&mut self) -> Result<(), Errno> {
        let record = self.current.clone().ok_or(Errno::EINVAL)?;
        let bytes = Box::new(record.encode()?);
        for copy in &mut self.copies {
            let file = copy.file.as_mut().ok_or(Errno::EINVAL)?;
            if copy.record.as_ref() == Some(&record) {
                file.flush()?;
                continue;
            }
            copy.record = None;
            file.save(&bytes[..])?;
            copy.record = Some(record.clone());
        }
        self.settled = true;
        Ok(())
    }
}
