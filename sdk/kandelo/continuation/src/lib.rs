//! Guest-local continuations for wasm32 Kandelo programs.
//!
//! Ownership: this static library implements the C API in
//! `continuation.h` and the private provider that `wasm-fork-instrument`
//! lowers (docs/fork-instrumentation.md). The program's musl owns the heap
//! and the threads: saved activations live in `calloc` blocks, so a
//! conservative collector can visit them, and the active continuation is
//! per pthread. A provider protocol violation ends the process with
//! `abort()`, as a failed C assertion would. Nothing here unwinds.
//!
//! The instrumenter finds the provider by its private
//! `__kandelo_local_continuation_*` wasm exports. It replaces the trapping
//! placeholders below and calls the other exported functions from the code
//! it generates.
// WHY wasm32 only: the provider is wasm module assembly and musl imports.
// A native build, such as CI's workspace test, compiles an empty crate.
#![cfg(target_arch = "wasm32")]
#![no_std]
// Per-pthread active continuation.
#![feature(thread_local)]
// `global_asm!` on wasm32: the placeholders and the wasm export names.
#![feature(asm_experimental_arch)]

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::{self, null_mut};

type Entry = unsafe extern "C" fn(*mut c_void);
type Visit = unsafe extern "C" fn(address: *mut c_void, size: usize, argument: *mut c_void);
// musl's pthread_t is a pointer.
type PthreadT = *mut c_void;

unsafe extern "C" {
    fn abort() -> !;
    fn calloc(count: usize, size: usize) -> *mut c_void;
    fn free(pointer: *mut c_void);
    fn __errno_location() -> *mut c_int;
    fn pthread_self() -> PthreadT;
    fn pthread_equal(a: PthreadT, b: PthreadT) -> c_int;
}

// musl's errno values (arch/generic/bits/errno.h), which Kandelo's kernel
// shares (crates/shared, `Errno`).
const EBUSY: c_int = 16;
const EXDEV: c_int = 18;
const EINVAL: c_int = 22;

// The trapping placeholders. The instrumenter replaces each body, so the
// compiler must not see one: inferring `noreturn` from the trap would let
// it delete the code after every call, and inlining one would leave an
// `unreachable` where the instrumenter expects the call it lowers. LLVM
// does not analyse module-level assembly, which keeps them opaque even
// under LTO. (The C provider compiled them in a separate translation unit
// without LTO for the same reason.)
macro_rules! placeholder {
    ($symbol:literal, $export:literal, $signature:literal) => {
        core::arch::global_asm!(
            concat!(".section .text.", $symbol, ",\"\",@"),
            concat!(".globl ", $symbol),
            concat!(".type ", $symbol, ",@function"),
            concat!(".export_name ", $symbol, ", __kandelo_local_continuation_", $export),
            concat!($symbol, ":"),
            concat!(".functype ", $symbol, " ", $signature),
            "unreachable",
            "end_function",
        );
    };
}

placeholder!("__kandelo_continuation_unwind_begin", "unwind_begin", "(i32) -> ()");
placeholder!("__kandelo_continuation_unwind_end", "unwind_end", "() -> ()");
placeholder!("__kandelo_continuation_rewind_begin", "rewind_begin", "(i32) -> ()");
placeholder!("__kandelo_continuation_rewind_end", "rewind_end", "() -> ()");
// Runs `entry` on the stack [bottom, top), moving the thread's shadow-stack
// window with the stack pointer and restoring the caller's on return.
placeholder!(
    "__kandelo_continuation_dispatch",
    "dispatch_v2",
    "(i32, i32, i32, i32, i32, i32) -> (i32)"
);
placeholder!("__kandelo_continuation_clear_reference", "clear_reference", "(i32, i32) -> ()");

unsafe extern "C" {
    // `unwind_end` and `rewind_begin` are only called by generated code.
    fn __kandelo_continuation_unwind_begin(record: *mut CapturePrefix);
    fn __kandelo_continuation_rewind_end();
    fn __kandelo_continuation_dispatch(
        record: *mut CapturePrefix,
        bottom: *mut c_void,
        top: *mut c_void,
        entry: Option<Entry>,
        argument: *mut c_void,
        resume: c_int,
    ) -> c_int;
    fn __kandelo_continuation_clear_reference(kind: u32, index: u32);
}

// Rust has no attribute for a wasm export name (C's `export_name`), so the
// provider functions below get theirs from an assembler directive. The
// symbol keeps its own name; the export is what the instrumenter reads.
macro_rules! export_name {
    ($symbol:literal, $export:literal) => {
        core::arch::global_asm!(concat!(
            ".export_name ",
            $symbol,
            ", __kandelo_local_continuation_",
            $export
        ));
    };
}

export_name!("__kandelo_continuation_dispatch_finish", "dispatch_finish");
export_name!("kandelo_continuation_suspend", "suspend");
export_name!("__kandelo_continuation_reserve", "reserve");
export_name!("__kandelo_continuation_commit", "commit");
export_name!("__kandelo_continuation_peek", "peek");
export_name!("__kandelo_continuation_next", "next");
export_name!("__kandelo_continuation_resume_peek", "resume_peek");
export_name!("__kandelo_continuation_vector_begin", "vector_begin");
export_name!("__kandelo_continuation_track_reference", "track_reference");
export_name!("__kandelo_continuation_vector_append", "vector_append");
export_name!("__kandelo_continuation_vector_finish", "vector_finish");
export_name!("__kandelo_continuation_vector_get", "vector_get");

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Phase {
    // Zero, so a calloc'd continuation starts fresh.
    Fresh = 0,
    Running,
    Capturing,
    Suspended,
    Replaying,
    Finished,
}

/// The control record the instrumenter's generated code reads and writes.
/// Offset zero holds the active frame payload, offset eight the saved stack
/// pointer, which the generated rewind control restores.
#[repr(C)]
struct CapturePrefix {
    frame: usize,
    reserved: u32,
    stack: usize,
    selector: u32,
}

const _: () = assert!(size_of::<usize>() == size_of::<u32>(), "wasm32 continuation frame layout");
const _: () = assert!(
    size_of::<CapturePrefix>() == 16 && offset_of!(CapturePrefix, stack) == 8,
    "continuation control prefix must match the instrumenter"
);

#[repr(C)]
struct ReferenceSlot {
    kind: u32,
    index: u32,
}

/// A frame's typed references, `size` slots after the header.
#[repr(C)]
pub struct ReferenceVector {
    size: u32,
    used: u32,
}

/// One saved activation. Its payload follows the header at a 16-byte
/// boundary; the whole block is zeroed because a conservative collector
/// can visit the alignment padding.
#[repr(C, align(16))]
struct Frame {
    allocation_next: *mut Frame,
    caller: *mut Frame,
    references: *mut ReferenceVector,
    size: usize,
}

const _: () = assert!(size_of::<Frame>() == 16, "frame payload starts at offset 16");

impl Frame {
    unsafe fn payload(frame: *mut Frame) -> *mut c_void {
        unsafe { frame.add(1).cast() }
    }
}

impl ReferenceVector {
    unsafe fn slot(vector: *mut ReferenceVector, position: u32) -> *mut ReferenceSlot {
        unsafe { vector.add(1).cast::<ReferenceSlot>().add(position as usize) }
    }
}

/// `struct kandelo_continuation`, opaque to C.
#[repr(C)]
pub struct Continuation {
    capture: CapturePrefix,
    allocations: *mut Frame,
    pending: *mut Frame,
    cursor: *mut Frame,
    parent: *mut Continuation,
    phase: Phase,
    owner: PthreadT,
    bottom: *mut c_void,
    top: *mut c_void,
    entry: Option<Entry>,
    argument: *mut c_void,
}

#[thread_local]
static ACTIVE: Cell<*mut Continuation> = Cell::new(null_mut());

fn require(condition: bool) {
    if !condition {
        unsafe { abort() }
    }
}

fn set_errno(value: c_int) {
    unsafe { *__errno_location() = value }
}

/// The continuation the generated code is driving on this thread.
fn active() -> *mut Continuation {
    let ctx = ACTIVE.get();
    require(!ctx.is_null());
    ctx
}

/// The frame between `reserve` and `commit`.
unsafe fn pending() -> *mut Frame {
    let frame = unsafe { (*active()).pending };
    require(!frame.is_null());
    frame
}

unsafe fn discard_capture(ctx: *mut Continuation) {
    unsafe {
        let mut frame = (*ctx).allocations;
        while !frame.is_null() {
            let next = (*frame).allocation_next;
            let vector = (*frame).references;
            if !vector.is_null() {
                for position in 0..(*vector).used {
                    let slot = ReferenceVector::slot(vector, position);
                    if (*slot).index != 0 {
                        __kandelo_continuation_clear_reference((*slot).kind, (*slot).index);
                    }
                }
                free(vector.cast());
            }
            free(frame.cast());
            frame = next;
        }
        (*ctx).allocations = null_mut();
        (*ctx).pending = null_mut();
        (*ctx).cursor = null_mut();
        (*ctx).capture.frame = 0;
        (*ctx).capture.stack = 0;
    }
}

/// # Safety
/// `continuation.h`: the caller owns the stack `[bottom, top)` and keeps it
/// alive until the continuation is destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kandelo_continuation_create(
    bottom: *mut c_void,
    top: *mut c_void,
    entry: Option<Entry>,
    argument: *mut c_void,
) -> *mut Continuation {
    if bottom.is_null() || bottom as usize >= top as usize || top as usize & 15 != 0 || entry.is_none()
    {
        set_errno(EINVAL);
        return null_mut();
    }
    // calloc sets errno when it fails. Zero is a fresh continuation.
    let ctx = unsafe { calloc(1, size_of::<Continuation>()) }.cast::<Continuation>();
    if !ctx.is_null() {
        unsafe {
            (*ctx).bottom = bottom;
            (*ctx).top = top;
            (*ctx).entry = entry;
            (*ctx).argument = argument;
        }
    }
    ctx
}

/// # Safety
/// `ctx` is null or a live continuation from `kandelo_continuation_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kandelo_continuation_enter(ctx: *mut Continuation) -> c_int {
    unsafe {
        if ctx.is_null() || ((*ctx).phase != Phase::Fresh && (*ctx).phase != Phase::Suspended) {
            set_errno(EINVAL);
            return -1;
        }
        let resume = (*ctx).phase == Phase::Suspended;
        let thread = pthread_self();
        if resume && pthread_equal((*ctx).owner, thread) == 0 {
            set_errno(EXDEV);
            return -1;
        }
        (*ctx).owner = thread;
        (*ctx).parent = ACTIVE.get();
        ACTIVE.set(ctx);
        (*ctx).phase = if resume { Phase::Replaying } else { Phase::Running };
        __kandelo_continuation_dispatch(
            &raw mut (*ctx).capture,
            (*ctx).bottom,
            (*ctx).top,
            (*ctx).entry,
            (*ctx).argument,
            c_int::from(resume),
        )
    }
}

/// # Safety
/// `ctx` is null or a live continuation from `kandelo_continuation_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kandelo_continuation_destroy(ctx: *mut Continuation) -> c_int {
    if ctx.is_null() {
        return 0;
    }
    unsafe {
        let phase = (*ctx).phase;
        if phase == Phase::Suspended && pthread_equal((*ctx).owner, pthread_self()) == 0 {
            set_errno(EXDEV);
            return -1;
        }
        if phase != Phase::Fresh && phase != Phase::Suspended && phase != Phase::Finished {
            set_errno(EBUSY);
            return -1;
        }
        discard_capture(ctx);
        free(ctx.cast());
    }
    0
}

/// Called by the dispatcher when `entry` returns or the capture finishes.
#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_dispatch_finish(suspended: c_int) {
    let ctx = active();
    unsafe {
        if suspended != 0 {
            require((*ctx).phase == Phase::Capturing && !(*ctx).cursor.is_null());
            require((*ctx).pending.is_null());
            let stack = (*ctx).capture.stack;
            require(stack >= (*ctx).bottom as usize && stack <= (*ctx).top as usize);
            (*ctx).phase = Phase::Suspended;
        } else {
            require((*ctx).phase == Phase::Running);
            (*ctx).phase = Phase::Finished;
        }
        ACTIVE.set((*ctx).parent);
        (*ctx).parent = null_mut();
    }
}

/// Suspends the active continuation, or ends its replay on resume.
///
/// The instrumenter treats this as the callee of the innermost saved
/// activation, so it must stay a distinct function.
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn kandelo_continuation_suspend() {
    let ctx = active();
    unsafe {
        if (*ctx).phase == Phase::Replaying {
            require((*ctx).cursor.is_null());
            __kandelo_continuation_rewind_end();
            (*ctx).phase = Phase::Running;
            discard_capture(ctx);
            return;
        }
        require((*ctx).phase == Phase::Running && (*ctx).allocations.is_null());
        (*ctx).phase = Phase::Capturing;
        __kandelo_continuation_unwind_begin(&raw mut (*ctx).capture);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_reserve(size: usize) -> *mut c_void {
    let ctx = active();
    unsafe {
        require((*ctx).phase == Phase::Capturing && (*ctx).pending.is_null());
        require(size >= size_of::<u32>() && size <= usize::MAX - size_of::<Frame>());
        let frame = calloc(1, size_of::<Frame>() + size).cast::<Frame>();
        require(!frame.is_null());
        (*frame).allocation_next = (*ctx).allocations;
        (*frame).size = size;
        (*ctx).allocations = frame;
        (*ctx).pending = frame;
        Frame::payload(frame)
    }
}

/// # Safety
/// Called by generated code with the payload `reserve` returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __kandelo_continuation_commit(payload: *mut c_void) {
    let ctx = active();
    unsafe {
        let frame = pending();
        require(Frame::payload(frame) == payload);
        (*frame).caller = (*ctx).cursor;
        (*ctx).cursor = frame;
        (*ctx).pending = null_mut();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_peek(size: usize) -> *mut c_void {
    let ctx = active();
    unsafe {
        let frame = (*ctx).cursor;
        require(!frame.is_null() && (*frame).size == size);
        Frame::payload(frame)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_next(size: usize) -> *mut c_void {
    let ctx = active();
    unsafe {
        let frame = (*ctx).cursor;
        require(!frame.is_null() && (*frame).size == size);
        (*ctx).cursor = (*frame).caller;
        Frame::payload(frame)
    }
}

/// The next activation to resume, as its one-based ordinal, or zero when
/// replay has consumed every saved frame.
#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_resume_peek(_signature: u32) -> u32 {
    let ctx = active();
    unsafe {
        let frame = (*ctx).cursor;
        if frame.is_null() {
            return 0;
        }
        // The first word of every payload is the zero-based activation ordinal.
        let ordinal = ptr::read_unaligned(Frame::payload(frame).cast::<u32>());
        ordinal + 1
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_vector_begin(size: u32) -> *mut ReferenceVector {
    unsafe {
        let frame = pending();
        require((*frame).references.is_null());
        let slots = size_of::<ReferenceSlot>();
        require(size as usize <= (usize::MAX - size_of::<ReferenceVector>()) / slots);
        let vector = calloc(1, size_of::<ReferenceVector>() + size as usize * slots)
            .cast::<ReferenceVector>();
        require(!vector.is_null());
        (*vector).size = size;
        (*frame).references = vector;
        vector
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_track_reference(kind: u32, index: u32) {
    unsafe {
        let vector = (*pending()).references;
        require(!vector.is_null() && (*vector).used < (*vector).size && index != 0);
        let slot = ReferenceVector::slot(vector, (*vector).used);
        require((*slot).index == 0);
        (*slot).kind = kind;
        (*slot).index = index;
    }
}

/// # Safety
/// Called by generated code with the vector `vector_begin` returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __kandelo_continuation_vector_append(
    vector: *mut ReferenceVector,
    index: u32,
) {
    unsafe {
        require(vector == (*pending()).references && (*vector).used < (*vector).size);
        require((*ReferenceVector::slot(vector, (*vector).used)).index == index);
        (*vector).used += 1;
    }
}

/// # Safety
/// Called by generated code with the vector `vector_begin` returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __kandelo_continuation_vector_finish(
    vector: *mut ReferenceVector,
) -> *mut ReferenceVector {
    unsafe {
        require(vector == (*pending()).references && (*vector).used == (*vector).size);
    }
    vector
}

/// # Safety
/// Called by generated code with a vector from a saved frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __kandelo_continuation_vector_get(
    vector: *const ReferenceVector,
    position: u32,
) -> u32 {
    unsafe {
        require(!vector.is_null() && position < (*vector).used);
        (*ReferenceVector::slot(vector.cast_mut(), position)).index
    }
}

/// # Safety
/// `continuation.h`: `ctx` is a live continuation whose owner stays
/// quiescent throughout the visit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kandelo_continuation_visit_saved(
    ctx: *const Continuation,
    visit: Option<Visit>,
    argument: *mut c_void,
) {
    unsafe {
        if (*ctx).phase != Phase::Suspended {
            return;
        }
        let Some(visit) = visit else { abort() };
        let stack = (*ctx).capture.stack;
        visit(stack as *mut c_void, (*ctx).top as usize - stack, argument);
        let mut frame = (*ctx).allocations;
        while !frame.is_null() {
            visit(Frame::payload(frame), (*frame).size, argument);
            frame = (*frame).allocation_next;
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}
