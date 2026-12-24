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
use core::ffi::{c_int, c_long, c_uint, c_void};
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
    // musl's pthread_once_t is an int and pthread_key_t an unsigned int.
    fn pthread_once(control: *mut c_int, routine: extern "C" fn()) -> c_int;
    fn pthread_key_create(key: *mut c_uint, destructor: extern "C" fn(*mut c_void)) -> c_int;
    fn pthread_setspecific(key: c_uint, value: *const c_void) -> c_int;
    fn gettid() -> c_int;
    fn getpid() -> c_int;
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn write(fd: c_int, bytes: *const c_void, count: usize) -> isize;
    fn _exit(status: c_int) -> !;
    fn syscall(number: c_long, ...) -> c_long;
}

// libc/musl-overlay/arch/wasm32posix/bits/syscall.h.in and musl's signal.h.
const SYS_GETTID: c_long = 202;
const SIGABRT: c_int = 6;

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
// Only a program instrumented to resume on demand reaches these three.
placeholder!("__kandelo_continuation_resolve_sites", "resolve_sites", "(i32, i32, i32) -> (i32)");
placeholder!("__kandelo_continuation_sites_map", "sites_map", "() -> (i32)");
placeholder!("__kandelo_continuation_set_sites_map", "set_sites_map", "(i32) -> ()");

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
    /// Put the resume functions of `count` sites of one module instance in
    /// new consecutive slots of this program instance's site table; returns
    /// the first.
    fn __kandelo_continuation_resolve_sites(module: u32, sites: *const Site, count: usize) -> u32;
    /// This instance's site map, null until `set_sites_map`. The instance
    /// keeps it in a wasm global.
    fn __kandelo_continuation_sites_map() -> *mut Sites;
    fn __kandelo_continuation_set_sites_map(sites: *mut Sites);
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
export_name!("__kandelo_continuation_reserve_library", "reserve_library");
export_name!("__kandelo_continuation_commit", "commit");
export_name!("__kandelo_continuation_peek", "peek");
export_name!("__kandelo_continuation_next", "next");
export_name!("__kandelo_continuation_resume_peek", "resume_peek");
export_name!("__kandelo_continuation_vector_begin", "vector_begin");
export_name!("__kandelo_continuation_track_reference", "track_reference");
export_name!("__kandelo_continuation_vector_append", "vector_append");
export_name!("__kandelo_continuation_vector_finish", "vector_finish");
export_name!("__kandelo_continuation_vector_get", "vector_get");
export_name!("__kandelo_continuation_resume_sites", "resume_sites");
export_name!("__kandelo_continuation_restored", "restored");
export_name!("__kandelo_continuation_leave", "leave");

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

/// One saved activation, in a block that holds its header and its payload.
/// The whole block is zeroed because a conservative collector can visit the
/// payload's padding.
///
/// WHY these offsets: the code that resumes a program on demand reads fork
/// frames and these alike, so `previous` and the payload are where a wasm32
/// linked fork frame has them (`WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET` and
/// `..._PAYLOAD_OFFSET` in crates/program-abi), and `slot` is at
/// `..._SLOT_OFFSET`.
#[repr(C)]
struct Frame {
    /// The site table slot that resumes this frame, in the instance whose map
    /// is `sites`.
    slot: u32,
    size: usize,
    /// The frame saved before this one: the next one inward.
    previous: *mut Frame,
    references: *mut ReferenceVector,
    /// The frame of this one's caller: the next one outward.
    caller: *mut Frame,
    /// The site map `slot` came from, null before the first resume.
    ///
    /// WHY its address identifies the instance: an instance that starts on a
    /// copy of another's memory, or on the memory itself (a forked child, a
    /// vfork child), has no map yet, and never frees the other's.
    sites: *const Sites,
}

const _: () = assert!(
    size_of::<Frame>() == 24
        && offset_of!(Frame, slot) == 0
        && offset_of!(Frame, previous) == 8,
    "continuation frames must match the generated resume code"
);

/// The block of a saved frame.
///
/// WHY the module comes before the frame: every word of `Frame` is in use, and
/// generated code fixes where its payload starts.
#[repr(C)]
struct FrameBlock {
    /// The module instance the frame's function belongs to: 0 for the program,
    /// or the ID a side module passes to `reserve_library`. A forked child and
    /// a new thread load the same side modules under the same IDs.
    module: u32,
    reserved: u32,
    frame: Frame,
}

const FRAME_BLOCK_PREFIX: usize = offset_of!(FrameBlock, frame);
const _: () = assert!(size_of::<FrameBlock>() == FRAME_BLOCK_PREFIX + size_of::<Frame>());

impl Frame {
    unsafe fn payload(frame: *mut Frame) -> *mut c_void {
        unsafe { frame.add(1).cast() }
    }

    unsafe fn block(frame: *mut Frame) -> *mut FrameBlock {
        unsafe { frame.byte_sub(FRAME_BLOCK_PREFIX).cast() }
    }

    /// Which call of which function `frame` stopped at.
    unsafe fn site(frame: *mut Frame) -> ModuleSite {
        unsafe {
            ModuleSite {
                module: (*Frame::block(frame)).module,
                site: ptr::read_unaligned(Frame::payload(frame).cast::<Site>()),
            }
        }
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
    /// The frames of the capture under way, innermost and outermost.
    innermost: *mut Frame,
    outermost: *mut Frame,
    pending: *mut Frame,
    /// The next frame to replay. On-demand programs have none.
    cursor: *mut Frame,
    /// Every saved frame whose function is not running, innermost first,
    /// linked by `caller`. A resume on demand brings back one function at a
    /// time, so a running continuation can still have saved callers.
    saved: *mut Frame,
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

/// Free the innermost saved frame and its references.
unsafe fn free_innermost(ctx: *mut Continuation) {
    unsafe {
        let frame = (*ctx).saved;
        (*ctx).saved = (*frame).caller;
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
        free(Frame::block(frame).cast());
    }
}

unsafe fn discard_saved(ctx: *mut Continuation) {
    unsafe {
        while !(*ctx).saved.is_null() {
            free_innermost(ctx);
        }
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
        discard_saved(ctx);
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
            // An entry that suspends in a tail call leaves no frame to save.
            require((*ctx).phase == Phase::Capturing && (*ctx).pending.is_null());
            let stack = (*ctx).capture.stack;
            require(stack >= (*ctx).bottom as usize && stack <= (*ctx).top as usize);
            // The caller of the last function that unwound may still be saved.
            if !(*ctx).outermost.is_null() {
                (*(*ctx).outermost).caller = (*ctx).saved;
                (*ctx).saved = (*ctx).innermost;
                (*ctx).innermost = null_mut();
                (*ctx).outermost = null_mut();
            }
            (*ctx).phase = Phase::Suspended;
        } else {
            require((*ctx).phase == Phase::Running && (*ctx).saved.is_null());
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
            discard_saved(ctx);
            return;
        }
        require((*ctx).phase == Phase::Running && (*ctx).outermost.is_null());
        (*ctx).phase = Phase::Capturing;
        __kandelo_continuation_unwind_begin(&raw mut (*ctx).capture);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_reserve(size: usize) -> *mut c_void {
    __kandelo_continuation_reserve_library(0, size)
}

/// Storage for a frame of module instance `module`.
#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_reserve_library(module: u32, size: usize) -> *mut c_void {
    let ctx = active();
    unsafe {
        require((*ctx).phase == Phase::Capturing && (*ctx).pending.is_null());
        require(size >= size_of::<u32>() && size <= usize::MAX - size_of::<FrameBlock>());
        let block = calloc(1, size_of::<FrameBlock>() + size).cast::<FrameBlock>();
        require(!block.is_null());
        (*block).module = module;
        let frame = &raw mut (*block).frame;
        (*frame).size = size;
        (*frame).previous = (*ctx).outermost;
        if (*ctx).outermost.is_null() {
            (*ctx).innermost = frame;
        } else {
            (*(*ctx).outermost).caller = frame;
        }
        (*ctx).outermost = frame;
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
        (*ctx).cursor = (*frame).previous;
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

/// Where a saved frame stopped: the first two words of its payload.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Site {
    /// The ordinal of the function's activation in its module.
    activation: u32,
    call: u32,
}

/// A site of one of the process's module instances.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct ModuleSite {
    module: u32,
    site: Site,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SiteEntry {
    site: ModuleSite,
    /// The site's slot in this instance's site table; zero is a free entry,
    /// because slot zero never holds a site.
    slot: u32,
}

/// The sites an instance can resume, by open addressing over `capacity`
/// entries, a power of two.
///
/// WHY the instance holds the map's address, not this thread's TLS: the slots
/// index the instance's own site table. A new pthread, a forked child and a
/// vfork child are new instances with empty tables, and the vfork child runs
/// on its parent's TLS and heap, where it must leave the parent's map alone.
/// A forked child cannot tell that case from its own, so it keeps the unused
/// copy of its parent's map; and what a vfork child allocates stays in the
/// parent's heap, as with any allocation it does not free.
#[repr(C)]
struct Sites {
    entries: Cell<*mut SiteEntry>,
    capacity: Cell<usize>,
    used: Cell<usize>,
}

/// Its destructor frees an exiting thread's map.
static mut SITES_KEY: c_uint = 0;
static mut SITES_KEY_ONCE: c_int = 0;

extern "C" fn create_sites_key() {
    extern "C" fn clear(_: *mut c_void) {
        // A later destructor may still resume a continuation, which starts
        // an empty map and sets the key again. The map is this instance's,
        // not the key's value, which a vfork child may have replaced.
        unsafe {
            let sites = __kandelo_continuation_sites_map();
            if !sites.is_null() {
                __kandelo_continuation_set_sites_map(null_mut());
                free((*sites).entries.get().cast());
                free(sites.cast());
            }
        }
    }
    require(unsafe { pthread_key_create(&raw mut SITES_KEY, clear) } == 0);
}

impl Sites {
    /// This instance's map, created empty on first use.
    unsafe fn of_instance<'a>() -> &'a Sites {
        unsafe {
            let mut sites = __kandelo_continuation_sites_map();
            if sites.is_null() {
                sites = calloc(1, size_of::<Sites>()).cast::<Sites>();
                require(!sites.is_null());
                __kandelo_continuation_set_sites_map(sites);
                // The destructor runs for a non-null value.
                require(pthread_once(&raw mut SITES_KEY_ONCE, create_sites_key) == 0);
                require(pthread_setspecific(SITES_KEY, sites.cast()) == 0);
            }
            &*sites
        }
    }

    /// The entry holding `site`, or the free one where it belongs.
    unsafe fn find(entries: *mut SiteEntry, capacity: usize, site: ModuleSite) -> *mut SiteEntry {
        let Site { activation, call } = site.site;
        let hash = (activation.wrapping_mul(0x9e37_79b1) ^ call ^ site.module.rotate_left(16))
            .wrapping_mul(0x85eb_ca6b);
        let mut at = (hash >> 7) as usize;
        loop {
            let entry = unsafe { entries.add(at & (capacity - 1)) };
            if unsafe { (*entry).slot == 0 || (*entry).site == site } {
                return entry;
            }
            at += 1;
        }
    }

    fn slot(&self, site: ModuleSite) -> u32 {
        if self.capacity.get() == 0 {
            return 0;
        }
        unsafe { (*Self::find(self.entries.get(), self.capacity.get(), site)).slot }
    }

    unsafe fn insert(&self, site: ModuleSite, slot: u32) {
        unsafe {
            if (self.used.get() + 1) * 2 > self.capacity.get() {
                let capacity = if self.capacity.get() == 0 { 64 } else { self.capacity.get() * 2 };
                let entries = calloc(capacity, size_of::<SiteEntry>()).cast::<SiteEntry>();
                require(!entries.is_null());
                for index in 0..self.capacity.get() {
                    let old = *self.entries.get().add(index);
                    if old.slot != 0 {
                        *Self::find(entries, capacity, old.site) = old;
                    }
                }
                free(self.entries.get().cast());
                self.entries.set(entries);
                self.capacity.set(capacity);
            }
            *Self::find(self.entries.get(), self.capacity.get(), site) = SiteEntry { site, slot };
            self.used.set(self.used.get() + 1);
        }
    }
}

/// Ask the host for every site without a slot that belongs to the module of
/// `first`, among it and its callers while `unknown`, and fill in the slots.
unsafe fn resolve(map: &Sites, first: *mut Frame, unknown: impl Fn(*mut Frame) -> bool) {
    unsafe {
        let module = Frame::site(first).module;
        let missing =
            |frame: *mut Frame| (*frame).slot == 0 && Frame::site(frame).module == module;
        let mut most = 0;
        let mut frame = first;
        while unknown(frame) {
            most += usize::from(missing(frame));
            frame = (*frame).caller;
        }
        let sites = calloc(most, size_of::<Site>()).cast::<Site>();
        require(!sites.is_null());
        let mut count = 0;
        frame = first;
        while unknown(frame) {
            let wanted = Frame::site(frame).site;
            if missing(frame) && !(0..count).any(|index| *sites.add(index) == wanted) {
                *sites.add(count) = wanted;
                count += 1;
            }
            frame = (*frame).caller;
        }
        let slot = __kandelo_continuation_resolve_sites(module, sites, count);
        require(slot != 0);
        for index in 0..count {
            map.insert(ModuleSite { module, site: *sites.add(index) }, slot + index as u32);
        }
        free(sites.cast());
        frame = first;
        while unknown(frame) {
            if missing(frame) {
                (*frame).slot = map.slot(Frame::site(frame));
            }
            frame = (*frame).caller;
        }
    }
}

/// The innermost saved frame, with the slot of the function that resumes it,
/// or null when no frame is saved.
///
/// The first call that finds a frame without one looks every frame up, so
/// one request to the host covers all of a module's. A frame that has its slot
/// is above callers that have theirs, so later calls look at new frames only.
unsafe fn innermost_with_slot(ctx: *mut Continuation) -> *mut Frame {
    unsafe {
        let innermost = (*ctx).saved;
        if innermost.is_null() {
            return innermost;
        }
        let map = Sites::of_instance();
        // Whether `frame` is one this call looks up.
        let unknown = |frame: *mut Frame| !frame.is_null() && !ptr::eq((*frame).sites, map);
        let mut frame = innermost;
        while unknown(frame) {
            (*frame).slot = map.slot(Frame::site(frame));
            frame = (*frame).caller;
        }
        // A request names one module's sites, so each pass takes the module
        // of the first frame that still has no slot.
        let mut first_missing = innermost;
        loop {
            while unknown(first_missing) && (*first_missing).slot != 0 {
                first_missing = (*first_missing).caller;
            }
            if !unknown(first_missing) {
                break;
            }
            resolve(map, first_missing, unknown);
        }
        frame = innermost;
        while unknown(frame) {
            (*frame).sites = map;
            frame = (*frame).caller;
        }
        innermost
    }
}

/// Resume on demand: the innermost saved frame, whose function goes on as if
/// its call to `kandelo_continuation_suspend` had returned. Null when a tail
/// call left no frame.
#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_resume_sites() -> *mut c_void {
    let ctx = active();
    unsafe {
        require((*ctx).phase == Phase::Replaying);
        (*ctx).phase = Phase::Running;
        (*ctx).cursor = null_mut();
        innermost_with_slot(ctx).cast()
    }
}

/// Generated code has restored the innermost saved frame.
#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_restored() {
    let ctx = active();
    unsafe {
        require((*ctx).phase == Phase::Running && !(*ctx).saved.is_null());
        free_innermost(ctx);
    }
}

/// A resumed function has returned or thrown: the frame of its caller, which
/// goes on from there, or null when the continuation has none left.
#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_leave() -> *mut c_void {
    let ctx = active();
    unsafe {
        require((*ctx).phase == Phase::Running);
        innermost_with_slot(ctx).cast()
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

/// Whether this process is a vfork child, which borrows the memory of the
/// thread that called vfork: libc caches a thread's id there, and a vfork
/// child, unlike a forked one, leaves the caller's in place.
fn in_vfork_child() -> bool {
    unsafe { c_long::from(gettid()) != syscall(SYS_GETTID) }
}

/// End a vfork child whose continuation is suspending with a live reference.
///
/// WHY: a frame saves a reference as an index into this instance's own table.
/// The parent would find the frame in its memory and look the index up in its
/// table, where it names nothing or another reference, and no instance can
/// hand a wasm reference to another. The continuation cannot be resumed, so
/// the parent finds it finished. Its records stay allocated, because
/// releasing them clears table entries that are the parent's.
///
/// WHY not `abort`: musl's `raise` sends to the cached thread id, the parent's.
unsafe fn refuse_reference_from_vfork_child() -> ! {
    const MESSAGE: &[u8] =
        b"kandelo: a vfork child cannot suspend a continuation that holds a reference\n";
    let ctx = active();
    unsafe {
        ACTIVE.set((*ctx).parent);
        (*ctx).parent = null_mut();
        (*ctx).innermost = null_mut();
        (*ctx).outermost = null_mut();
        (*ctx).pending = null_mut();
        (*ctx).cursor = null_mut();
        (*ctx).saved = null_mut();
        (*ctx).phase = Phase::Finished;
        write(2, MESSAGE.as_ptr().cast(), MESSAGE.len());
        kill(getpid(), SIGABRT);
        _exit(127)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __kandelo_continuation_track_reference(kind: u32, index: u32) {
    unsafe {
        let vector = (*pending()).references;
        require(!vector.is_null() && (*vector).used < (*vector).size && index != 0);
        if in_vfork_child() {
            refuse_reference_from_vfork_child();
        }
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
        let Some(visit) = visit else { abort() };
        if (*ctx).phase == Phase::Suspended {
            let stack = (*ctx).capture.stack;
            visit(stack as *mut c_void, (*ctx).top as usize - stack, argument);
        }
        let mut frame = (*ctx).saved;
        while !frame.is_null() {
            visit(Frame::payload(frame), (*frame).size, argument);
            frame = (*frame).caller;
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}
