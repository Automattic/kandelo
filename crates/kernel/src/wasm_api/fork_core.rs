//! The guest's side of `fork` (`crates/process-runtime`), for JavaScript hosts.
//!
//! Each program's Worker calls these through its own instance of the kernel
//! (`direct`), so they run in the thread that forks. The thread's state is one
//! block of kernel memory of a fixed size, made at the first call that needs
//! it and freed with the thread's descriptor.
//!
//! WHY none of this holds the kernel lock, except to make the block: the state
//! belongs to one thread, and mapping memory waits for the kernel Worker,
//! which may be waiting for the lock.
//!
//! A call answers with a number from 0, a negative errno with which the
//! program's `fork` fails, or [`abi::FAULT`]: then the program cannot go on, and
//! [`Report`] says why.
use super::direct::{Bkl, DirectThread, current_thread, on_shared_stack, on_stack, read_proc, reserve_stack};
use super::*;
use wasm_posix_shared::fork_core as abi;
use process_runtime::{
    Error, Fault, Forks, Frame, Kind, Make, Module, Object, Operation, OutOfBounds, Program, RecordCursor, Source, Step,
    Width, release_records,
};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    /// Map `bytes` of new memory in the calling program, by a system call of
    /// this thread. Returns the address or a negative errno.
    fn host_proc_map(bytes: u64) -> i64;
    /// Unmap such memory. Returns 0 or a negative errno.
    fn host_proc_unmap(addr: u64, bytes: u64) -> i32;
    /// Give the calling program pages of its own at `addr` for `bytes`, where
    /// it still shares some with a `fork` relative. Returns 0 or a negative
    /// errno.
    fn host_proc_make_private(addr: u64, bytes: u64) -> i32;
}

/// What a call says beside its number. The host reads it from kernel memory.
#[repr(C)]
#[derive(Clone, Copy)]
struct Report {
    /// The next step (`abi::STEP_*`, `abi::MAKE_*`), or the kind of the listed
    /// record.
    kind: u32,
    module: u32,
    /// What to do with references, the number of the one to make, or the
    /// record's owner.
    detail: u32,
    /// The name of the export to call, or why the program cannot go on: UTF-8
    /// in kernel memory.
    text: u32,
    text_bytes: u32,
    _pad: u32,
    /// An address and a size or value that belong to it.
    at: u64,
    found: u64,
    /// What [`kernel_fork_core_read_frames`] read.
    frames: [Frame; abi::FRAMES],
}

impl Report {
    fn say(&mut self, text: &'static str) {
        (self.text, self.text_bytes) = (text.as_ptr() as u32, text.len() as u32);
    }
}

const BLOCK_BYTES: usize = 32 * 1024;
const STATE_BYTES: usize = 24 * 1024 + 512;

/// All that the kernel keeps for the forks of one thread.
///
/// WHY a fixed size: kernel memory never shrinks, so whatever grows with the
/// program stays in the program's memory (`docs/fork-instrumentation.md`).
#[repr(C, align(16))]
pub(super) struct ForkCore {
    forks: Forks,
    cursor: RecordCursor,
    report: Report,
    /// The thread's own kernel stack has 4 KiB, too little for this. An
    /// overflow of this one damages only this block.
    stack: [u8; STACK_BYTES],
}

const STACK_BYTES: usize = BLOCK_BYTES - STATE_BYTES - size_of::<Report>() - 64;
const _: () = assert!(size_of::<ForkCore>() <= BLOCK_BYTES);
// The host reads them (host/src/program/fork-core.ts).
const _: () = assert!(core::mem::offset_of!(Report, frames) == 40 && size_of::<Frame>() == 24);

struct Memory(u32);

impl Program for Memory {
    fn read(&self, at: u64, into: &mut [u8]) -> Result<(), OutOfBounds> {
        read_proc(self.0, at, into.as_mut_ptr() as usize, into.len()).then_some(()).ok_or(OutOfBounds(at))
    }

    fn write(&mut self, at: u64, from: &[u8]) -> Result<(), Error> {
        let write = || unsafe { host_proc_write_bytes(self.0 as i32, at, from.as_ptr(), from.len() as u32) };
        let mut result = write();
        if result == wasm_posix_shared::PROCESS_PAGE_SHARED {
            // An earlier `fork` shared the page. No later one can before the
            // write is done: this thread is the one that forks.
            // SAFETY: a host import that takes only numbers.
            match unsafe { host_proc_make_private(at, from.len() as u64) } {
                0 => result = write(),
                error => return Err(Error::Errno(errno(error.into()))),
            }
        }
        if result == 0 { Ok(()) } else { Err(OutOfBounds(at).into()) }
    }

    fn map(&mut self, bytes: u64) -> Result<u64, Errno> {
        // SAFETY: a host import that takes only numbers.
        let at = unsafe { host_proc_map(bytes) };
        u64::try_from(at).map_err(|_| errno(at))
    }

    fn unmap(&mut self, at: u64, bytes: u64) -> Result<(), Errno> {
        // SAFETY: as above.
        match unsafe { host_proc_unmap(at, bytes) } {
            0 => Ok(()),
            error => Err(errno(error.into())),
        }
    }
}

fn errno(negative: i64) -> Errno {
    u32::try_from(-negative).ok().and_then(Errno::from_u32).unwrap_or(Errno::EIO)
}

fn width(bytes: u32) -> Width {
    if bytes == 8 { Width::W64 } else { Width::W32 }
}

fn kind(number: u32) -> Result<Kind, Error> {
    u16::try_from(number).ok().and_then(Kind::new).ok_or(Error::Fault(Fault {
        what: "no such kind of record", at: number.into(), found: 0,
    }))
}

impl ForkCore {
    fn answer(&mut self, result: Result<u64, Error>) -> i64 {
        match result {
            Ok(value) => value as i64,
            Err(Error::Errno(errno)) => -i64::from(errno as u32),
            Err(Error::Fault(Fault { what, at, found })) => {
                let report = &mut self.report;
                report.say(what);
                (report.at, report.found) = (at, found);
                abi::FAULT
            }
        }
    }
}

/// Run `act` on the state of this thread's forks, on the block's stack.
fn with(act: impl FnOnce(&mut Forks, &mut Memory, &mut Report, &mut RecordCursor) -> Result<u64, Error>) -> i64 {
    let Some((thread, core)) = current_thread().and_then(|thread| Some((thread, core_of(thread)?))) else {
        return -i64::from(Errno::EINVAL as u32);
    };
    let mut memory = Memory(thread.pid());
    let mut result = 0;
    // SAFETY: the block is this thread's alone, and lives as long as its
    // descriptor. No call into it is made while another runs: the crate calls
    // back only for memory.
    let top = unsafe { &raw mut (*core).stack } as usize + STACK_BYTES;
    on_stack(top & !15, || {
        let core = unsafe { &mut *core };
        let outcome = act(&mut core.forks, &mut memory, &mut core.report, &mut core.cursor);
        result = core.answer(outcome);
    });
    result
}

fn core_of(thread: &DirectThread) -> Option<*mut ForkCore> {
    let core = thread.fork_core.get();
    (!core.is_null()).then_some(core)
}

const LAYOUT: alloc::alloc::Layout = alloc::alloc::Layout::new::<ForkCore>();

/// Free `thread`'s block. The caller holds the kernel lock.
pub(super) fn release(thread: &DirectThread) {
    if let Some(core) = core_of(thread) {
        // SAFETY: made by `kernel_fork_core_open` with this layout, and the
        // thread's Worker is gone.
        unsafe { alloc::alloc::dealloc(core.cast(), LAYOUT) };
    }
}

/// Make this thread's block, for a program whose pointers have
/// `pointer_bytes` and a thread whose system call channel is at `channel`.
/// Returns the address of its [`Report`], or 0 if there is no memory for it.
/// `never` is 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_open(pointer_bytes: u32, channel: u64, never: u32) -> usize {
    let Some(thread) = current_thread() else { return 0 };
    if core_of(thread).is_none() {
        reserve_stack(never);
        let _bkl = Bkl::acquire();
        on_shared_stack(|| {
            // SAFETY: the layout is not empty; the state is written in place
            // before anything reads it.
            unsafe {
                let core: *mut ForkCore = alloc::alloc::alloc_zeroed(LAYOUT).cast();
                if !core.is_null() {
                    (&raw mut (*core).forks).write(Forks::new(width(pointer_bytes), channel));
                    (&raw mut (*core).cursor).write(RecordCursor::new(width(pointer_bytes), 0));
                    thread.fork_core.set(core);
                }
            }
        });
    }
    // SAFETY: only the address is taken.
    core_of(thread).map_or(0, |core| unsafe { &raw const (*core).report } as usize)
}

/// `largest_frame` is negative for a module that replays its frames.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_add_module(id: u32, prefix: u32, largest_frame: i64) -> i64 {
    with(|forks, _, _, _| {
        forks.add_module(Module { id, prefix, largest_frame: u32::try_from(largest_frame).ok() }).map(|()| 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_remove_module(id: u32) -> i64 {
    with(|forks, _, _, _| forks.remove_module(id).map(|()| 0))
}

/// Start one of `abi::SAVE` and the like, whose steps
/// [`kernel_fork_core_step`] gives. What `at`, `own` and `own_bytes` mean
/// depends on the operation; the others are 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_begin(operation: u32, at: u64, own: u64, own_bytes: u64) -> i64 {
    with(|forks, _, _, _| {
        let operation = match operation {
            abi::SAVE => Operation::Save,
            abi::SEAL => Operation::Seal,
            abi::RESUME => Operation::Resume { failed: at != 0 },
            abi::RESUME_EXHAUSTED => Operation::ResumeExhausted,
            abi::RESUME_CHILD => {
                Operation::ResumeChild { stack: at, own: (own != 0).then_some((own, own_bytes)) }
            }
            abi::FINISH => Operation::Finish,
            abi::CANCEL => Operation::Cancel,
            abi::SAVE_TABLES => Operation::SaveTables,
            abi::RESTORE_TABLES => Operation::RestoreTables { records: at },
            _ => return Err(Error::Errno(Errno::EINVAL)),
        };
        forks.begin(operation).map(|()| 0)
    })
}

/// Take the answer to the step before, and put the next one in the report.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_step(answer: u32) -> i64 {
    with(|forks, memory, report, _| {
        match forks.step(memory, answer)? {
            Step::Done => report.kind = abi::STEP_DONE,
            Step::Call { module, export, argument } => {
                (report.kind, report.module, report.at) = (abi::STEP_CALL, module, argument);
                report.say(export.name());
            }
            Step::WriteIdentity { module, at } => {
                (report.kind, report.module, report.at) = (abi::STEP_WRITE_IDENTITY, module, at);
            }
            Step::CheckIdentity { module, at } => {
                (report.kind, report.module, report.at) = (abi::STEP_CHECK_IDENTITY, module, at);
            }
            Step::References(phase) => {
                (report.kind, report.detail) = (abi::STEP_REFERENCES, phase as u32);
            }
            Step::AddRecords => report.kind = abi::STEP_ADD_RECORDS,
        }
        Ok(0)
    })
}

/// `Forks::reserve_frame`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_reserve_frame(module: u32, bytes: u64) -> i64 {
    with(|forks, memory, _, _| forks.reserve_frame(memory, module, bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_commit_frame(module: u32, at: u64) -> i64 {
    with(|forks, memory, _, _| forks.commit_frame(memory, module, at).map(|()| 0))
}

/// Put the next frames of the saved stack, from the outermost, behind the
/// report and return how many there are, or 0 after the last one.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_read_frames() -> i64 {
    with(|forks, memory, report, _| {
        let count = forks.read_frames(memory, &mut report.frames)?;
        Ok(count as u64)
    })
}

/// The frame that is replayed next: its module and function in the high and
/// low half, or `abi::NO_FRAME`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_next_frame() -> i64 {
    with(|forks, memory, _, _| {
        let next = forks.next_frame(memory)?;
        Ok(next.map_or(abi::NO_FRAME as u64, |(module, function)| u64::from(module) << 32 | u64::from(function)))
    })
}

/// A module looks at the frame that is replayed next, or takes it if `take`
/// is 1.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_replay_frame(module: u32, bytes: u64, take: u32) -> i64 {
    with(|forks, memory, _, _| forks.replay_frame(memory, module, bytes, take != 0))
}

/// The memory a `vfork` child needs of its own for the saved stack.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_prefix_bytes() -> i64 {
    with(|forks, _, _, _| forks.prefix_bytes())
}

/// The errno for which no more frames can be saved, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_exhausted() -> i64 {
    with(|forks, _, _, _| Ok(forks.exhausted().map_or(0, |errno| errno as u32 as u64)))
}

/// The address of the records of the fork that is under way, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_records() -> i64 {
    with(|forks, _, _, _| Ok(forks.records()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_reserve_record(number: u32, module: u32, owner: u32, bytes: u64) -> i64 {
    with(|forks, memory, _, _| forks.reserve_record(memory, kind(number)?, module, owner, bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_commit_record(at: u64) -> i64 {
    with(|forks, memory, _, _| forks.commit_record(memory, at).map(|()| 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_find_record(number: u32, module: u32, owner: u32, ordinal: u32) -> i64 {
    with(|forks, memory, _, _| forks.find_record(memory, kind(number)?, module, owner, ordinal))
}

/// Put the next record in the report and return 1, or return 0 after the last
/// one. `first`, if it is not 0, starts with the records at that address.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_next_record(pointer_bytes: u32, first: u64) -> i64 {
    with(|_, memory, report, cursor| {
        if first != 0 {
            *cursor = RecordCursor::new(width(pointer_bytes), first);
        }
        let Some(record) = cursor.next(memory)? else { return Ok(0) };
        (report.kind, report.module, report.detail) = (record.kind as u32, record.module, record.owner);
        (report.at, report.found) = (record.at, record.bytes.into());
        Ok(1)
    })
}

/// The records of `abi::SAVE_TABLES`, which now belong to the caller.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_take_records() -> i64 {
    with(|forks, _, _, _| Ok(forks.take_records()))
}

/// Unmap the records at `first`, which were taken.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_release_records(pointer_bytes: u32, first: u64) -> i64 {
    with(|_, memory, _, _| release_records(memory, width(pointer_bytes), first).map(|()| 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_mark_table(module: u32, owner: u32, first: u64, count: u64) -> i64 {
    with(|forks, _, _, _| forks.mark_table(module, owner, first, count).map(|()| 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_changed_pages(module: u32, owner: u32) -> i64 {
    with(|forks, _, _, _| Ok(forks.changed_pages(module, owner).into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_changed_page(module: u32, owner: u32, ordinal: u32) -> i64 {
    with(|forks, _, _, _| forks.changed_page(module, owner, ordinal))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_saves_table(module: u32, owner: u32) -> i64 {
    with(|forks, _, _, _| Ok(forks.saves_table(module, owner).into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_set_saves_table(module: u32, owner: u32, saves: u32) -> i64 {
    with(|forks, _, _, _| forks.set_saves_table(module, owner, saves != 0).map(|()| 0))
}

/// Two names for one table, each a module and an owner; the second one's
/// module saves it.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_share_table(module: u32, owner: u32, source: u32, source_owner: u32) -> i64 {
    with(|forks, _, _, _| forks.share_table((module, owner), (source, source_owner)).map(|()| 0))
}

// References (`process_runtime::Forks`). `values` is an address in the program
// and a size.

/// `source` is a `process_runtime::Source`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_add_reference(source: u32, module: u32, detail: u32) -> i64 {
    with(|forks, memory, _, _| {
        let source = Source::new(source).ok_or(Error::Errno(Errno::EINVAL))?;
        Ok(forks.add_reference(memory, source, module, detail)?.into())
    })
}

/// The source of a reference in bits 60 to 62, its module in bits 32 to 59,
/// and its detail below.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_reference(id: u32) -> i64 {
    with(|forks, memory, _, _| {
        let found = forks.reference(memory, id)?;
        Ok(u64::from(found.source as u32) << 60 | u64::from(found.module) << 32 | u64::from(found.detail))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_begin_list(length: u32) -> i64 {
    with(|forks, memory, _, _| Ok(forks.begin_list(memory, length)?.into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_append_to_list(list: u32, id: u32) -> i64 {
    with(|forks, memory, _, _| forks.append_to_list(memory, list, id).map(|()| 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_finish_list(list: u32) -> i64 {
    with(|forks, memory, _, _| Ok(forks.finish_list(memory, list)?.into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_in_list(list: u32, index: u32) -> i64 {
    with(|forks, memory, _, _| Ok(forks.in_list(memory, list, index)?.into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_has_layouts(module: u32) -> i64 {
    with(|forks, memory, _, _| Ok(forks.has_layouts(memory, module)?.into()))
}

/// Where the host writes the layouts of a module's objects.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_add_layouts(module: u32, bytes: u32) -> i64 {
    with(|forks, memory, _, _| forks.add_layouts(memory, module, bytes))
}

/// `made_layout` is 0 for an object that can be made from its contents.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_define_object(
    id: u32, module: u32, ty: u32, layout: u32, array: u32, values: u64, bytes: u32, references: u32,
    made_layout: u32, made_low: u64, made_high: u64, made_references: u32,
) -> i64 {
    with(|forks, memory, _, _| {
        let made = (made_layout != 0).then_some((made_layout, [made_low, made_high], made_references));
        let object = Object { module, ty, layout, array: array != 0, values: (values, bytes), references, made };
        forks.define_object(memory, id, &object).map(|()| 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_value_bytes(id: u32, module: u32, layout: u32) -> i64 {
    with(|forks, memory, _, _| Ok(forks.value_bytes(memory, id, module, layout)?.into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_load_object(
    id: u32, module: u32, ty: u32, layout: u32, array: u32, values: u64, bytes: u32,
) -> i64 {
    with(|forks, memory, _, _| {
        Ok(forks.load_object(memory, id, module, (ty, layout), array != 0, (values, bytes))?.into())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_define_exception(
    id: u32, module: u32, tag: u32, layout: u32, values: u64, bytes: u32, ids: u64, count: u32,
) -> i64 {
    with(|forks, memory, _, _| {
        forks.define_exception(memory, id, (module, tag, layout), (values, bytes), (ids, count)).map(|()| 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_load_exception(
    id: u32, module: u32, tag: u32, layout: u32, values: u64, bytes: u32, ids: u64, count: u32,
) -> i64 {
    with(|forks, memory, _, _| {
        forks.load_exception(memory, id, (module, tag, layout), (values, bytes), (ids, count)).map(|()| 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_exception_index(id: u32) -> i64 {
    with(|forks, memory, _, _| Ok(forks.exception_index(memory, id)?.into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_take_scratch(bytes: u64) -> i64 {
    with(|forks, memory, _, _| forks.take_scratch(memory, bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_give_back_scratch(at: u64, bytes: u64) -> i64 {
    with(|forks, memory, _, _| forks.give_back_scratch(memory, at, bytes).map(|()| 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_scratch_bytes() -> i64 {
    with(|forks, _, _, _| forks.scratch_bytes())
}

/// A child reads the references among the records at `records` before its
/// modules exist. For a `vfork` child `borrowed` is 1, and it has scratch
/// memory at `own`.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_open_references(records: u64, borrowed: u32, own: u64, own_bytes: u64) -> i64 {
    with(|forks, memory, _, _| {
        forks.open_references(memory, records, (borrowed != 0).then_some((own, own_bytes))).map(|()| 0)
    })
}

/// Put in the report what the host does next to make the reference `root`, or
/// all of them for 0, and return 1; or return 0 if there is nothing left.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_fork_core_make_reference(root: u32) -> i64 {
    with(|forks, memory, report, _| {
        let Some(make) = forks.make_reference(memory, root)? else { return Ok(0) };
        (report.kind, report.module, report.detail) = match make {
            Make::Publish { module, ordinal, id } => {
                report.at = ordinal.into();
                (abi::MAKE_PUBLISH, module, id)
            }
            Make::Allocate { module, id } => (abi::MAKE_ALLOCATE, module, id),
            Make::Fill { module, id } => (abi::MAKE_FILL, module, id),
            Make::Exception { module, id } => (abi::MAKE_EXCEPTION, module, id),
        };
        Ok(1)
    })
}
