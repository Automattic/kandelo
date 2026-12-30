//! Requests of whoever owns the machine (`runtime_core::machine_request`).

use super::*;
use crate::machine_request::with;
use crate::process_table::ProcessTable;
use wasm_posix_shared::machine_request_wire::LAST;

/// Take on request `id`, which the first `record_len` bytes of the buffer
/// describe (`machine_request_wire`), and put the beginning of its answer in
/// their place. Returns what [`kernel_machine_answer`] does. `id` is the
/// host's, and free again when the answer has ended.
///
/// A request that is longer than the buffer comes in pieces, each with a call
/// like this. The return value is 0 after each piece but the last. After
/// `-EAGAIN` the host waits for the notice and asks for the answer: that is 0
/// when it can give the next piece. The first piece has at least the header and
/// the name.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_machine_request(id: u32, record_len: u32, buffer_ptr: *mut u8, buffer_len: u32) -> i32 {
    returned(lent(buffer_ptr, buffer_len).and_then(|bytes| {
        let piece = bytes.get(..record_len as usize).ok_or(Errno::EINVAL)?;
        begin(Event::Request { id, room: buffer_len, piece })?;
        over(request(id, record_len as usize, bytes))
    }))
}

/// The machine's owner makes `event` now, until [`over`]. A machine that
/// records notes it in its replication log. `EBUSY` for a copy that follows
/// a log: its owner gives it nothing, and the kernel makes the recorded
/// requests ([`replay`]).
fn begin(event: Event<&[u8]>) -> Result<(), Errno> {
    if host_event(event) { Ok(()) } else { Err(Errno::EBUSY) }
}

/// The event that [`begin`] allowed is over, with `result`.
fn over<R>(result: R) -> R {
    host_event_over();
    result
}

/// Take the piece of request `id` in the first `record_len` bytes of
/// `bytes`, and put the beginning of the answer in their place.
fn request(id: u32, record_len: usize, bytes: &mut [u8]) -> Result<(usize, bool), Errno> {
    let result = (|| {
        // What programs stored through mappings before this must not go over
        // the bytes that it writes.
        fence(id)?;
        let _gkl = GklGuard::acquire();
        let complete = with(|requests| requests.take(id, table()?, &mut WasmHostIO, &bytes[..record_len]))?;
        if complete { answer(id, bytes) } else { Ok((0, false)) }
    })();
    finish_machine_scm_rights_cleanup_if_pending();
    result
}

/// Give `out` the next bytes of the answer to request `id`.
fn next_answer(id: u32, out: &mut [u8]) -> Result<(usize, bool), Errno> {
    let result = (|| {
        // A read observes stores already made through a mapping.
        fence(id)?;
        let _gkl = GklGuard::acquire();
        answer(id, out)
    })();
    finish_machine_scm_rights_cleanup_if_pending();
    result
}

/// Do what the owner of the recording machine did with request `id` and
/// `room` bytes for the answer: it gave `piece`, or took more of the answer.
/// Nobody reads the answer here; what the request does to the machine is
/// what a copy needs.
pub(super) fn replay(id: u32, room: u32, piece: Option<&[u8]>) {
    let mut bytes = alloc::vec![0u8; room as usize];
    let _ = match piece {
        Some(piece) if piece.len() <= bytes.len() => {
            bytes[..piece.len()].copy_from_slice(piece);
            request(id, piece.len(), &mut bytes)
        }
        Some(_) => Err(Errno::EINVAL),
        None => next_answer(id, &mut bytes),
    };
}

/// Give the host the next bytes of the answer to request `id`. Returns how
/// many, with `LAST` if the answer ends with them, and `-EAGAIN` if the host
/// has to wait for a `KIND_MACHINE_REQUEST` notice.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_machine_answer(id: u32, buffer_ptr: *mut u8, buffer_len: u32) -> i32 {
    returned(lent(buffer_ptr, buffer_len).and_then(|out| {
        begin(Event::Answer { id, room: buffer_len })?;
        over(next_answer(id, out))
    }))
}

/// The host wants no more of the answer to request `id`, which is over.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_machine_request_end(id: u32) {
    if begin(Event::RequestEnd { id }).is_ok() {
        over(end(id));
    }
}

/// The request `id` is over.
pub(super) fn end(id: u32) {
    with(|requests| requests.end(id));
    finish_machine_scm_rights_cleanup_if_pending();
}

/// See `fence_channel_storage`. The path is not resolved here, so every mapped
/// file is fenced (free when nothing is mapped). An error ends the request.
fn fence(id: u32) -> Result<(), Errno> {
    fence_all_mapped_files().inspect_err(|_| with(|requests| requests.end(id)))
}

fn answer(id: u32, out: &mut [u8]) -> Result<(usize, bool), Errno> {
    with(|requests| requests.answer(id, table()?, &mut WasmHostIO, out))
}

/// The processes, of which there is always the first.
fn table() -> Result<&'static mut ProcessTable, Errno> {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    table.ensure_init()?;
    Ok(table)
}

fn returned(result: Result<(usize, bool), Errno>) -> i32 {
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
    // SAFETY: nothing else has these bytes until the call returns.
    Ok(unsafe { slice::from_raw_parts_mut(buffer, room as usize) })
}
