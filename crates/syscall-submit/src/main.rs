//! Deliver a filled-in syscall channel request to the kernel.
//!
//! A program implements `kandelo.syscall-submit.v1` or `.v2` by importing one
//! function, `submit(channel, flags, reserved) -> i32`; the versions differ
//! only in how the program ends a signal handler (docs/program-extensions.md).
//! The program writes its request
//! into its channel exactly as before (number, arguments, request flags and
//! any record) and calls `submit`; when `submit` returns 0, the channel holds
//! the result. How the request reached the kernel is decided here, not in the
//! program: libc and the Go runtime both call this one function, so neither
//! knows whether the call ran in the Worker's in-thread kernel or went to the
//! kernel Worker over the channel.
//!
//! The kernel's build compiles this source twice, for memory32 and memory64
//! programs; the channel address is a `usize`, so the source is the same. The
//! host builds each module once and instantiates the one that matches a
//! program in every process and pthread Worker, on that program's memory. It chooses one export per Worker
//! and passes it to the program as the extension's import:
//!
//! | Export | In-thread kernel | Heap safepoints |
//! |---|---|---|
//! | `submit_channel_unbounded` | no | no |
//! | `submit_channel_bounded` | no | yes |
//! | `submit_direct_unbounded` | yes | no |
//! | `submit_direct_bounded` | yes | yes |
//!
//! WHY FOUR EXPORTS RATHER THAN STATE: this module has no memory of its own.
//! It imports the program's memory, and anything it kept there (a static, a
//! stack frame, a TLS block) would sit at an address the linker chose inside
//! the program's address space. `build-wasm.sh` refuses an artifact with data
//! segments, a start function or a stack pointer for that reason. Whether the
//! Worker has an in-thread kernel, and whether its engine needs heap
//! safepoints, are fixed for the Worker's life, so the host picks the export
//! instead of this module remembering the answer.
//!
//! THE MODULE NEVER CALLS PROGRAM CODE. Fork instrumentation captures and
//! replays a program's own frames and cannot capture a frame of this module,
//! and a signal handler may call `fork`. As a leaf import, a wait in here is
//! like any other import call to fork instrumentation. Signal delivery,
//! restart and cancellation stay in the program.
//!
//! A `no_main` binary rather than a `cdylib`: rustc exports `__heap_base` and
//! `__data_end` from every wasm `cdylib`, and this module has neither.
#![cfg_attr(any(target_arch = "wasm32", target_arch = "wasm64"), no_std)]
#![cfg_attr(any(target_arch = "wasm32", target_arch = "wasm64"), no_main)]
#![cfg_attr(target_arch = "wasm32", feature(stdarch_wasm_atomic_wait))]
#![cfg_attr(target_arch = "wasm64", feature(simd_wasm64, stdarch_wasm_atomic_wait))]

#[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
fn main() {
    panic!("the syscall submit module must be built for wasm32 or wasm64");
}

#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
mod wasm {
    #[cfg(target_arch = "wasm32")]
    use core::arch::wasm32::{memory_atomic_notify, memory_atomic_wait32, unreachable};
    #[cfg(target_arch = "wasm64")]
    use core::arch::wasm64::{memory_atomic_notify, memory_atomic_wait32, unreachable};
    use core::sync::atomic::{AtomicI32, Ordering};
    use wasm_posix_shared::{channel, direct_entry, syscall_submit, ChannelStatus};

    // The import module and function names, and the export names below, are
    // `wasm_posix_shared::syscall_submit`'s; attributes need literals, so
    // the kernel's build script (crates/kernel/build/syscall_submit.rs)
    // checks each built module against it.
    #[link(wasm_import_module = "kandelo_syscall_submit_host")]
    unsafe extern "C" {
        /// [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] The host's
        /// `kernel_heap_safepoint`: allocate from JavaScript so a garbage
        /// collection this Worker's VM began can finish, and return the next
        /// wait bound in nanoseconds, or a negative value when none is needed.
        /// See `libc/glue/channel_syscall.c` and docs/browser-support.md,
        /// "JavaScriptCore garbage collection and blocked workers".
        fn heap_safepoint() -> i64;
        /// The Worker's in-thread kernel entry, `kernel_direct_syscall`
        /// (docs/in-thread-kernel.md). Only the `submit_direct_*` exports
        /// call it; a host without an in-thread kernel never picks them.
        fn direct(channel: u64) -> i32;
    }

    const FIRST_BOUND_NS: i64 = syscall_submit::FIRST_BOUND_NS;
    const UNBOUNDED: i64 = -1;
    /// `memory.atomic.wait32`'s answer when the timeout expired.
    const TIMED_OUT: i32 = 2;

    const IDLE: i32 = ChannelStatus::Idle as i32;
    const PENDING: i32 = ChannelStatus::Pending as i32;
    const TEARDOWN: i32 = ChannelStatus::Teardown as i32;

    /// `submit` returns this for a nonzero `flags` or `reserved`: version 1
    /// defines none, and a caller that sets them expects behavior this
    /// version does not have.
    const EINVAL: i32 = -22;

    fn status(chan: usize) -> &'static AtomicI32 {
        // SAFETY: the program passes its own channel, which lies in this
        // module's (the program's) memory and is 4-byte aligned. Out of
        // bounds traps, as any program access would.
        unsafe { &*((chan + channel::STATUS_OFFSET) as *const AtomicI32) }
    }

    fn first_bound(bounded: bool) -> i64 {
        if bounded { FIRST_BOUND_NS } else { UNBOUNDED }
    }

    /// Wait while the status word holds `value`, calling the heap safepoint
    /// whenever a bounded wait expires.
    fn wait_while(word: &AtomicI32, value: i32, bounded: bool) {
        let mut bound = first_bound(bounded);
        while word.load(Ordering::SeqCst) == value {
            // SAFETY: `word` is an aligned i32 in this module's memory.
            let answer = unsafe { memory_atomic_wait32(word.as_ptr(), value, bound) };
            if answer == TIMED_OUT {
                // SAFETY: a host import with no preconditions.
                let next = unsafe { heap_safepoint() };
                bound = if next > 0 { next } else { UNBOUNDED };
            }
        }
    }

    /// Hand the request to the kernel Worker and wait for its answer.
    fn over_channel(chan: usize, bounded: bool) {
        let word = status(chan);
        // The host retired this channel while the program ran (it ends the
        // Worker): no request may follow, so leave Wasm, as after a wait.
        if word.load(Ordering::SeqCst) == TEARDOWN {
            unreachable()
        }
        word.store(PENDING, Ordering::SeqCst);
        // SAFETY: `word` is an aligned i32 in this module's memory.
        unsafe { memory_atomic_notify(word.as_ptr(), 1) };
        wait_while(word, PENDING, bounded);
        // The host tore this channel down (the Wasmtime runner after
        // exit_group): no result follows, so leave Wasm.
        if word.load(Ordering::SeqCst) == TEARDOWN {
            unreachable()
        }
    }

    /// The in-thread call ended this process (a default signal action). The
    /// kernel Worker runs termination, and this thread must not run program
    /// code again: wait on the idle channel until the host retires it (any
    /// status change), then leave Wasm, as a retired channel wait does.
    fn park_exited(chan: usize, bounded: bool) -> ! {
        wait_while(status(chan), IDLE, bounded);
        unreachable()
    }

    fn syscall_number(chan: usize) -> u32 {
        // SAFETY: the number field is an aligned u32 the caller just wrote.
        unsafe { *((chan + channel::SYSCALL_OFFSET) as *const u32) }
    }

    fn submit(chan: usize, flags: i32, reserved: i32, direct_kernel: bool, bounded: bool) -> i32 {
        if flags != 0 || reserved != 0 {
            return EINVAL;
        }
        // The kernel decides each call's eligibility. The syscall-number
        // check here only spares a call the kernel would refuse, and keeps a
        // Worker that never makes an eligible call from attaching a kernel
        // instance at all.
        if direct_kernel && direct_entry::offered(syscall_number(chan)) {
            // SAFETY: a host import; the kernel validates the channel.
            match unsafe { direct(chan as u64) } {
                direct_entry::DONE => return 0,
                direct_entry::EXITED => park_exited(chan, bounded),
                _ => {}
            }
        }
        over_channel(chan, bounded);
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn submit_channel_unbounded(chan: usize, flags: i32, reserved: i32) -> i32 {
        submit(chan, flags, reserved, false, false)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn submit_channel_bounded(chan: usize, flags: i32, reserved: i32) -> i32 {
        submit(chan, flags, reserved, false, true)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn submit_direct_unbounded(chan: usize, flags: i32, reserved: i32) -> i32 {
        submit(chan, flags, reserved, true, false)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn submit_direct_bounded(chan: usize, flags: i32, reserved: i32) -> i32 {
        submit(chan, flags, reserved, true, true)
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        unreachable()
    }
}
