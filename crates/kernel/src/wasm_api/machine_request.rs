//! Requests of whoever owns the machine (`runtime_core::machine_request`).

use super::*;
use crate::machine_request::with;
use wasm_posix_shared::machine_request_wire::LAST;

/// Take on request `id`, which the first `record_len` bytes of the buffer
/// describe (`machine_request_wire`), and put the beginning of its answer in
/// their place. Returns what [`kernel_machine_answer`] does. `id` is the
/// host's, and free again when the answer has ended.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_machine_request(id: u32, record_len: u32, buffer_ptr: *mut u8, buffer_len: u32) -> i32 {
    let begun = lent(buffer_ptr, buffer_len).and_then(|bytes| {
        let record = bytes.get(..record_len as usize).ok_or(Errno::EINVAL)?;
        with(|requests| requests.begin(id, record))
    });
    match begun {
        Ok(()) => kernel_machine_answer(id, buffer_ptr, buffer_len),
        Err(error) => -(error as i32),
    }
}

/// Give the host the next bytes of the answer to request `id`. Returns how
/// many, with `LAST` if the answer ends with them, and `-EAGAIN` if the host
/// has to wait for a `KIND_MACHINE_REQUEST` notice.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_machine_answer(id: u32, buffer_ptr: *mut u8, buffer_len: u32) -> i32 {
    let result = lent(buffer_ptr, buffer_len).and_then(|out| {
        // A read observes stores already made through a mapping; see
        // `fence_channel_storage`. The path is not resolved here, so every
        // mapped file is fenced (free when nothing is mapped).
        fence_all_mapped_files()?;
        let process = inspection_init()?;
        with(|requests| requests.answer(id, process, &mut WasmHostIO, out))
    });
    match result {
        Ok((given, last)) => given as i32 | if last { LAST } else { 0 },
        Err(error) => -(error as i32),
    }
}

/// The buffer that the host lends for one call.
fn lent<'a>(buffer: *mut u8, room: u32) -> Result<&'a mut [u8], Errno> {
    if buffer.is_null() || room >= LAST as u32 {
        return Err(Errno::EFAULT);
    }
    // SAFETY: nothing else has these bytes until the call returns, and each
    // caller drops one view of them before it makes another.
    Ok(unsafe { slice::from_raw_parts_mut(buffer, room as usize) })
}
