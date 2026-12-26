//! The page's check that a saved computer belongs to its image
//! (`runtime_core::saved_computer::BaseCheck`). It never writes.
use runtime_core::saved_computer::{BaseCheck, FileHost, Note, Refusal};
use spin::Mutex;
use wasm_posix_shared::Errno;

unsafe extern "C" {
    fn host_disk_open(request: u32, name: *const u8, length: u32, create: u32);
    fn host_disk_list(request: u32);
    fn host_disk_len(handle: u32) -> i64;
    fn host_disk_read(handle: u32, offset: i64, pointer: *mut u8, length: u32) -> i32;
    fn host_disk_close(handle: u32);
}

#[derive(Clone)]
struct Snapshots;

fn error(status: i64) -> Errno {
    Errno::from_u32(status.unsigned_abs() as u32).unwrap_or(Errno::EIO)
}

impl FileHost for Snapshots {
    fn open(&self, request: u32, name: &[u8], create: bool) {
        unsafe { host_disk_open(request, name.as_ptr(), name.len() as u32, u32::from(create)) }
    }
    fn list(&self, request: u32) {
        unsafe { host_disk_list(request) }
    }
    fn len(&self, handle: u32) -> Result<u64, Errno> {
        let length = unsafe { host_disk_len(handle) };
        u64::try_from(length).map_err(|_| error(length))
    }
    fn read(&self, handle: u32, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
        let length = u32::try_from(bytes.len()).map_err(|_| Errno::EOVERFLOW)?;
        match unsafe { host_disk_read(handle, offset, bytes.as_mut_ptr(), length) } {
            0 => Ok(()),
            status => Err(error(status.into())),
        }
    }
    fn close(&self, handle: u32) {
        unsafe { host_disk_close(handle) }
    }
    fn remove(&self, _request: u32, _name: &[u8]) {}
    fn write(&self, _handle: u32, _offset: u64, _bytes: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    fn flush(&self, _handle: u32) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    fn truncate(&self, _handle: u32, _length: u64) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    fn flush_names(&self) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    fn note(&self, _note: Note, _text: &str) {}
}

static CHECK: Mutex<Option<BaseCheck<Snapshots>>> = Mutex::new(None);

/// 0 while the check waits for an answer. 1 when the computer started from the
/// image, 2 when nothing here did, 3 when the files do not prove either, and a
/// negated errno when they could not be read.
fn status(result: Option<Result<bool, Refusal>>) -> i32 {
    match result {
        None => 0,
        Some(Ok(true)) => 1,
        Some(Ok(false)) => 2,
        Some(Err(Refusal::Failed(error))) => -(error as i32),
        Some(Err(_)) => 3,
    }
}

/// Begin the check. The words are the SHA-256 digest of the image.
#[unsafe(no_mangle)]
pub extern "C" fn sm_saved_computer_check(
    word0: u32, word1: u32, word2: u32, word3: u32, word4: u32, word5: u32, word6: u32, word7: u32,
) -> i32 {
    let mut base = [0; 32];
    for (word, bytes) in [word0, word1, word2, word3, word4, word5, word6, word7].into_iter().zip(base.chunks_exact_mut(4)) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    let (check, result) = BaseCheck::start(Snapshots, base);
    *CHECK.lock() = Some(check);
    status(result)
}

/// One name, in answer to `host_disk_list`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sm_disk_name(request: u32, name: *const u8, length: u32) -> i32 {
    let name = unsafe { core::slice::from_raw_parts(name, length as usize) };
    let named = CHECK.lock().as_mut().ok_or(Errno::EINVAL).and_then(|check| check.name(request, name));
    named.map_or_else(|error| -(error as i32), |()| 0)
}

/// The answer to `request`: a handle, 0, or a negated errno. Returns what
/// `sm_saved_computer_check` does.
#[unsafe(no_mangle)]
pub extern "C" fn sm_disk_reply(request: u32, answer: i32) -> i32 {
    let answer = u32::try_from(answer).map_err(|_| error(answer.into()));
    let result = CHECK.lock().as_mut().ok_or(Errno::EINVAL).and_then(|check| check.reply(request, answer));
    match result {
        Ok(result) => status(result),
        Err(error) => -(error as i32),
    }
}
