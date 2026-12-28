//! The files of a saved computer, by name, as the host holds them.
use alloc::boxed::Box;
use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::future::{Future, poll_fn};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, Waker};
use spin::Mutex;
use wasm_posix_shared::Errno;

use super::Refusal;
use crate::positioned_storage::PositionedStorage;

/// The files of a computer. Names are relative to it.
///
/// The first three calls only ask. The host answers later, never from inside
/// the call, with [`Runner::reply`] (and [`Runner::name`] for a list). Browser
/// storage opens files asynchronously; everything on an open file is at once.
pub trait FileHost: Clone + Send + Sync + 'static {
    /// Answered with a handle, or `ENOENT` when there is no such file and
    /// `create` is false. The files belong to this computer alone.
    fn open(&self, request: u32, name: &[u8], create: bool);
    /// Answered with 0, also when there is no such file.
    fn remove(&self, request: u32, name: &[u8]);
    /// Answered with 0 after one name for each file.
    fn list(&self, request: u32);

    fn len(&self, handle: u32) -> Result<u64, Errno>;
    fn read(&self, handle: u32, offset: u64, bytes: &mut [u8]) -> Result<(), Errno>;
    fn write(&self, handle: u32, offset: u64, bytes: &[u8]) -> Result<(), Errno>;
    fn flush(&self, handle: u32) -> Result<(), Errno>;
    fn truncate(&self, handle: u32, length: u64) -> Result<(), Errno>;
    /// The host remembers a file it could not close.
    fn close(&self, handle: u32);
    /// Make the names of files durable, where the platform can.
    fn flush_names(&self) -> Result<(), Errno>;
    /// Tell the operator.
    fn note(&self, text: &str);
}

/// What the kernel needs beside the files.
pub trait DiskHost: FileHost {
    /// Load the image the host was configured with. Answered with 0, as a file.
    fn load_image(&self, request: u32);
    /// The image [`Self::load_image`] loaded.
    fn image_read(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno>;
    /// Milliseconds on a clock that does not go back.
    fn now_ms(&self) -> u64;
    fn random(&self, bytes: &mut [u8]) -> Result<(), Errno>;
    /// Write back what programs stored through shared mappings.
    fn fence_mappings(&self) -> Result<(), Errno>;
    /// Whether an open file could become `bytes` longer. Answered with 0, or
    /// with `ENOSPC`. The file is as long as before then.
    fn room(&self, request: u32, handle: u32, bytes: u64);
    /// What is left of the room for disks changed.
    fn storage(&self, left: super::Storage);
    /// An operation ended.
    fn done(&self, operation: super::Operation, result: Result<super::Mounted, Refusal>);
}

/// Files a computer can have. Real ones have a dozen.
const MAX_NAMES: usize = 4096;

/// One task and its files. It runs until it asks the host something. The
/// answer is what wakes it, so it needs no waker.
pub(super) struct Runner<H, T> {
    pub(super) files: Files<H>,
    task: Option<Pin<Box<dyn Future<Output = T> + Send>>>,
}

impl<H: FileHost, T> Runner<H, T> {
    pub(super) fn new(host: H) -> Self {
        Self { files: Files::new(host), task: None }
    }

    pub(super) fn is_running(&self) -> bool {
        self.task.is_some()
    }

    /// `Some` when the task ended without asking anything.
    pub(super) fn start(&mut self, task: impl Future<Output = T> + Send + 'static) -> Option<T> {
        self.task = Some(Box::pin(task));
        self.poll()
    }

    /// One file name, in answer to [`FileHost::list`].
    pub(super) fn name(&self, request: u32, name: &[u8]) -> Result<(), Errno> {
        self.files.question.lock().name(request, name)
    }

    /// The answer to `request`; what the task gave if it ended.
    pub(super) fn reply(&mut self, request: u32, answer: Result<u32, Errno>) -> Result<Option<T>, Errno> {
        self.files.question.lock().reply(request, answer)?;
        Ok(self.poll())
    }

    fn poll(&mut self) -> Option<T> {
        let task = self.task.as_mut()?;
        let Poll::Ready(result) = task.as_mut().poll(&mut Context::from_waker(Waker::noop())) else { return None };
        self.task = None;
        Some(result)
    }
}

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
    refused: Arc<AtomicBool>,
}

impl<H: FileHost> Files<H> {
    pub(super) fn new(host: H) -> Self {
        Self { host, question: Arc::default(), refused: Arc::default() }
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

    pub(super) async fn load_image(&self) -> Result<(), Errno>
    where
        H: DiskHost,
    {
        self.ask(H::load_image).await.map(drop)
    }

    fn file(&self, handle: u32) -> File<H> {
        File(Arc::new(Open { host: self.host.clone(), handle, refused: self.refused.clone() }))
    }

    /// Whether `file` could become `bytes` longer.
    pub(super) async fn has_room(&self, file: &File<H>, bytes: u64) -> Result<bool, Errno>
    where
        H: DiskHost,
    {
        let handle = file.0.handle;
        match self.ask(|host, request| host.room(request, handle, bytes)).await {
            Ok(_) => Ok(true),
            Err(Errno::ENOSPC) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Whether storage refused a write for want of room.
    pub(super) fn has_refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// [`Self::has_refused`], and forget it.
    pub(super) fn take_refused(&self) -> bool {
        self.refused.swap(false, Ordering::Relaxed)
    }

    pub(super) fn cleanup_failed(&self, what: &str, error: Errno) {
        self.host.note(&format!("{what} ({error:?})."));
    }
}

struct Open<H: FileHost> {
    host: H,
    handle: u32,
    /// Shared by all files: storage had no room for a write.
    refused: Arc<AtomicBool>,
}

impl<H: FileHost> Open<H> {
    fn watched(&self, result: Result<(), Errno>) -> Result<(), Errno> {
        if result == Err(Errno::ENOSPC) {
            self.refused.store(true, Ordering::Relaxed);
        }
        result
    }
}

impl<H: FileHost> Drop for Open<H> {
    fn drop(&mut self) {
        self.host.close(self.handle);
    }
}

/// An open file. The last copy closes it.
#[derive(Clone)]
pub(super) struct File<H: FileHost>(Arc<Open<H>>);

impl<H: FileHost> File<H> {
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

    pub(super) fn boxed(&self) -> Box<dyn PositionedStorage + Send> {
        Box::new(self.clone())
    }
}

impl<H: FileHost> PositionedStorage for File<H> {
    fn len(&mut self) -> Result<u64, Errno> {
        self.0.host.len(self.0.handle)
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let result = self.0.host.read(self.0.handle, offset, bytes);
        // Reading past the end is the reader's doing.
        if result.is_err() && self.len()? < offset.saturating_add(bytes.len() as u64) {
            return Err(Errno::EIO);
        }
        result
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        self.0.watched(self.0.host.write(self.0.handle, offset, bytes))
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.0.watched(self.0.host.flush(self.0.handle))
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.watched(self.0.host.truncate(self.0.handle, length))
    }
}
