//! The files of a saved computer, by name, as the host holds them.
use alloc::boxed::Box;
use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::future::poll_fn;
use core::task::Poll;
use spin::Mutex;
use wasm_posix_shared::Errno;

use super::Refusal;
use super::journals::Fault;
use crate::positioned_storage::PositionedStorage;

/// What this machine needs from its host. Names are relative to the computer.
///
/// The first four calls only ask. The host answers later, never from inside
/// the call, with [`super::reply`] (and [`super::name`] for a list). Browser
/// storage opens files asynchronously; everything on an open file is at once.
pub trait DiskHost: Clone + Send + Sync + 'static {
    /// Answered with a handle, or `ENOENT` when there is no such file and
    /// `create` is false. The files belong to this computer alone.
    fn open(&self, request: u32, name: &[u8], create: bool);
    /// Answered with 0, also when there is no such file.
    fn remove(&self, request: u32, name: &[u8]);
    /// Answered with 0 after one [`super::name`] for each file.
    fn list(&self, request: u32);
    /// Load the image the host was configured with. Answered with 0.
    fn load_image(&self, request: u32);

    fn len(&self, handle: u32) -> Result<u64, Errno>;
    fn read(&self, handle: u32, offset: u64, bytes: &mut [u8]) -> Result<(), Errno>;
    fn write(&self, handle: u32, offset: u64, bytes: &[u8]) -> Result<(), Errno>;
    fn flush(&self, handle: u32) -> Result<(), Errno>;
    fn truncate(&self, handle: u32, length: u64) -> Result<(), Errno>;
    /// The host remembers a file it could not close.
    fn close(&self, handle: u32);
    /// Make the names of files durable, where the platform can.
    fn flush_names(&self) -> Result<(), Errno>;

    /// The image [`Self::load_image`] loaded.
    fn image_read(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno>;
    /// Milliseconds on a clock that does not go back.
    fn now_ms(&self) -> u64;
    fn random(&self, bytes: &mut [u8]) -> Result<(), Errno>;
    /// Write back what programs stored through shared mappings.
    fn fence_mappings(&self) -> Result<(), Errno>;
    /// Tell the operator.
    fn note(&self, note: Note, text: &str);
    /// An operation ended.
    fn done(&self, operation: super::Operation, result: Result<super::Outcome, Refusal>);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Note {
    General,
    Upgrade,
}

/// Files a computer can have. Real ones have a dozen.
const MAX_NAMES: usize = 4096;

/// The one question a host may have open.
#[derive(Default)]
pub(super) struct Question {
    request: u32,
    asked: bool,
    answer: Option<Result<u32, Errno>>,
    names: Vec<Vec<u8>>,
}

impl Question {
    fn is(&self, request: u32) -> Result<(), Errno> {
        (self.asked && self.answer.is_none() && self.request == request).then_some(()).ok_or(Errno::EINVAL)
    }

    pub(super) fn name(&mut self, request: u32, name: &[u8]) -> Result<(), Errno> {
        self.is(request)?;
        if self.names.len() == MAX_NAMES { return Err(Errno::ENOMEM); }
        self.names.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        let mut copy = Vec::new();
        copy.try_reserve_exact(name.len()).map_err(|_| Errno::ENOMEM)?;
        copy.extend_from_slice(name);
        self.names.push(copy);
        Ok(())
    }

    pub(super) fn reply(&mut self, request: u32, answer: Result<u32, Errno>) -> Result<(), Errno> {
        self.is(request)?;
        self.answer = Some(answer);
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Files<H> {
    pub(super) host: H,
    pub(super) question: Arc<Mutex<Question>>,
    /// The first call on an open file that the host failed.
    failure: Arc<Mutex<Option<Errno>>>,
}

impl<H: DiskHost> Files<H> {
    pub(super) fn new(host: H) -> Self {
        Self { host, question: Arc::default(), failure: Arc::default() }
    }

    async fn ask(&self, ask: impl FnOnce(&H, u32)) -> Result<u32, Errno> {
        let request = {
            let mut question = self.question.lock();
            question.request = question.request.wrapping_add(1);
            question.asked = true;
            question.answer = None;
            question.names.clear();
            question.request
        };
        ask(&self.host, request);
        poll_fn(|_| {
            let mut question = self.question.lock();
            match question.answer.take() {
                Some(answer) => {
                    question.asked = false;
                    Poll::Ready(answer)
                }
                None => Poll::Pending,
            }
        })
        .await
    }

    pub(super) async fn open(&self, name: &str) -> Result<Option<File<H>>, Errno> {
        match self.ask(|host, request| host.open(request, name.as_bytes(), false)).await {
            Ok(handle) => Ok(Some(self.file(handle))),
            Err(Errno::ENOENT) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn create(&self, name: &str) -> Result<File<H>, Errno> {
        let handle = self.ask(|host, request| host.open(request, name.as_bytes(), true)).await?;
        Ok(self.file(handle))
    }

    pub(super) async fn exists(&self, name: &str) -> Result<bool, Errno> {
        Ok(self.open(name).await?.is_some())
    }

    pub(super) async fn remove(&self, name: &str) -> Result<(), Errno> {
        self.ask(|host, request| host.remove(request, name.as_bytes())).await.map(drop)
    }

    pub(super) async fn list(&self) -> Result<Vec<Vec<u8>>, Errno> {
        self.ask(H::list).await?;
        Ok(core::mem::take(&mut self.question.lock().names))
    }

    pub(super) async fn load_image(&self) -> Result<(), Errno> {
        self.ask(H::load_image).await.map(drop)
    }

    fn file(&self, handle: u32) -> File<H> {
        File(Arc::new(Open { host: self.host.clone(), handle, failure: self.failure.clone() }))
    }

    /// Have the kernel use open files. The kernel reports bad contents and a
    /// failure of the host alike, and only the first says something about the
    /// disk.
    pub(super) fn attempt<T>(&self, run: impl FnOnce() -> Result<T, Errno>) -> Result<T, Fault> {
        *self.failure.lock() = None;
        let result = run();
        match self.failure.lock().take() {
            Some(error) => Err(Fault::Storage(error)),
            None => result.map_err(Fault::Refused),
        }
    }

    pub(super) fn cleanup_failed(&self, what: &str, error: Errno) {
        self.host.note(Note::General, &format!("{what} ({error:?})."));
    }
}

struct Open<H: DiskHost> {
    host: H,
    handle: u32,
    failure: Arc<Mutex<Option<Errno>>>,
}

impl<H: DiskHost> Open<H> {
    fn note<T>(&self, result: Result<T, Errno>) -> Result<T, Errno> {
        if let Err(error) = &result {
            self.failure.lock().get_or_insert(*error);
        }
        result
    }
}

impl<H: DiskHost> Drop for Open<H> {
    fn drop(&mut self) {
        self.host.close(self.handle);
    }
}

/// An open file. The last copy closes it.
#[derive(Clone)]
pub(super) struct File<H: DiskHost>(Arc<Open<H>>);

impl<H: DiskHost> File<H> {
    #[cfg(test)]
    pub(super) fn handle(&self) -> u32 {
        self.0.handle
    }

    /// The bytes, when the file is exactly as long as `buffer`.
    pub(super) fn read_whole<const N: usize>(&self) -> Result<Option<[u8; N]>, Errno> {
        if self.0.host.len(self.0.handle)? != N as u64 {
            return Ok(None);
        }
        let mut bytes = [0; N];
        self.0.host.read(self.0.handle, 0, &mut bytes)?;
        Ok(Some(bytes))
    }

    /// Replace the contents and flush them.
    pub(super) fn save(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        self.write_all_at(0, bytes)?;
        self.truncate(bytes.len() as u64)?;
        self.flush()
    }

    pub(super) fn empty(&mut self) -> Result<(), Errno> {
        self.truncate(0)?;
        self.flush()
    }

    pub(super) fn digest(&self) -> Result<[u8; 32], Errno> {
        let Open { host, handle, .. } = &*self.0;
        crate::storage_digest::digest(host.len(*handle)?, |offset, bytes| {
            host.read(*handle, offset, bytes)?;
            Ok(bytes.len())
        })
    }

    pub(super) fn boxed(&self) -> Box<dyn PositionedStorage + Send> {
        Box::new(self.clone())
    }
}

impl<H: DiskHost> PositionedStorage for File<H> {
    fn len(&mut self) -> Result<u64, Errno> {
        self.0.note(self.0.host.len(self.0.handle))
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let result = self.0.host.read(self.0.handle, offset, bytes);
        // Reading past the end is the reader's doing.
        if result.is_err() && self.len()? < offset.saturating_add(bytes.len() as u64) {
            return Err(Errno::EIO);
        }
        self.0.note(result)
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        self.0.note(self.0.host.write(self.0.handle, offset, bytes))
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.0.note(self.0.host.flush(self.0.handle))
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.note(self.0.host.truncate(self.0.handle, length))
    }
}
