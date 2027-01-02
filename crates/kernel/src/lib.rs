#![cfg_attr(any(target_arch = "wasm32", target_arch = "wasm64"), no_std)]
#![cfg_attr(any(target_arch = "wasm32", target_arch = "wasm64"), no_main)]
#![cfg_attr(target_arch = "wasm64", feature(simd_wasm64))]
#![cfg_attr(
    all(feature = "direct-entry", target_arch = "wasm32"),
    feature(thread_local, stdarch_wasm_atomic_wait, asm_experimental_arch)
)]

extern crate alloc;
extern crate kandelo_shared;

// This crate is the Wasm FFI shell over the engine-agnostic runtime-core.
// Re-export the runtime so `wasm_api.rs` and downstream keep flat
// `crate::<mod>` paths (e.g. `crate::process::HostIO`, `crate::syscalls::…`,
// `crate::current_time_secs`).
pub use runtime_core::*;

#[cfg(any(test, target_arch = "wasm32", target_arch = "wasm64"))]
mod lifecycle;

#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
pub mod wasm_api;

#[cfg(any(test, target_arch = "wasm32", target_arch = "wasm64"))]
mod heap_growth;

#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
pub mod memory_grow;

#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
mod wasm {
    use core::alloc::{GlobalAlloc, Layout};
    use core::cell::UnsafeCell;
    use core::hint::spin_loop;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use dlmalloc::Dlmalloc;

    /// Reclaiming allocator for the dedicated kernel Wasm instance.
    ///
    /// WebAssembly memory cannot shrink, so "reclaiming" means that freed
    /// chunks remain inside the kernel heap and are reused by later
    /// allocations. That distinction is load-bearing: process serialization,
    /// pipes, directory entries, and syscall scratch structures are transient.
    /// A monotonic allocator turns ordinary long-running fork/pipe churn into
    /// eventual exhaustion of the kernel's fixed one-gibibyte linear memory.
    ///
    /// `dlmalloc` is also the allocator Rust uses for ordinary
    /// wasm32-unknown-unknown programs. Its Wasm system backend grows from the
    /// current end of linear memory, keeping allocator-owned pages disjoint
    /// from linker data and host scratch allocations.
    struct KernelAllocator {
        locked: AtomicBool,
        allocator: UnsafeCell<Dlmalloc<KernelPages>>,
    }

    /// dlmalloc's page source: its Wasm system backend, except that pages come
    /// from [`crate::memory_grow::grow`], the kernel's one growth path.
    struct KernelPages;

    unsafe extern "C" {
        static __heap_base: u8;
        static __heap_end: u8;
    }

    static LINKER_HEAP_DONATED: AtomicBool = AtomicBool::new(false);
    /// What [`KernelPages`] adds at once. See [`KernelAllocator::allocate`].
    static MOST_PAGES: AtomicUsize = AtomicUsize::new(usize::MAX);

    /// 1 MiB.
    const GROWTH_PAGES: usize = 16;

    // SAFETY: as dlmalloc's own Wasm backend: regions are fresh pages (or the
    // linker's unused heap, handed out once) and are never released.
    unsafe impl dlmalloc::Allocator for KernelPages {
        fn alloc(&self, size: usize) -> (*mut u8, usize, u32) {
            // The linker's heap between __heap_base and __heap_end is free
            // memory the module starts with; hand it out first, once.
            let base = unsafe { &__heap_base as *const u8 as usize };
            let end = unsafe { &__heap_end as *const u8 as usize };
            if size != 0 && base != 0 && end > base && end - base >= size
                && !LINKER_HEAP_DONATED.swap(true, Ordering::Relaxed)
            {
                // Nothing below the heap is ever free.
                crate::kernel_memory::count_use(base, 0);
                return (base as *mut u8, end - base, 0);
            }
            let page_size = self.page_size();
            let needed = size.div_ceil(page_size).min(MOST_PAGES.load(Ordering::Relaxed));
            // One growth costs the engine about 0.1 ms, however large it is:
            // too much for each 64 KiB of a file. Near the end of the memory,
            // only what is needed may still fit.
            let mut pages = needed.max(GROWTH_PAGES);
            let mut previous = crate::memory_grow::grow(pages);
            if previous == usize::MAX && pages != needed {
                pages = needed;
                previous = crate::memory_grow::grow(pages);
            }
            if previous == usize::MAX {
                return (core::ptr::null_mut(), 0, 0);
            }
            let start = previous * page_size;
            let bytes = pages * page_size;
            // As dlmalloc's backend: never hand out a region that ends at the
            // top of the address space.
            if start.wrapping_add(bytes) == 0 {
                return (start as *mut u8, bytes - 16, 0);
            }
            (start as *mut u8, bytes, 0)
        }

        fn remap(&self, _ptr: *mut u8, _old: usize, _new: usize, _can_move: bool) -> *mut u8 {
            core::ptr::null_mut()
        }

        fn free_part(&self, _ptr: *mut u8, _old: usize, _new: usize) -> bool {
            false
        }

        fn free(&self, _ptr: *mut u8, _size: usize) -> bool {
            false
        }

        fn can_release_part(&self, _flags: u32) -> bool {
            false
        }

        fn allocates_zeros(&self) -> bool {
            true
        }

        fn page_size(&self) -> usize {
            64 * 1024
        }
    }

    impl KernelAllocator {
        const fn new() -> Self {
            Self {
                locked: AtomicBool::new(false),
                allocator: UnsafeCell::new(Dlmalloc::new_with_allocator(KernelPages)),
            }
        }

        fn lock(&self) -> KernelAllocatorGuard<'_> {
            // The platform contract runs the kernel instance in one dedicated
            // worker and serializes syscall dispatch. The imported memory is
            // nevertheless shared and built with atomics, so keep allocator
            // integrity explicit if host dispatch ever becomes concurrent.
            while self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                while self.locked.load(Ordering::Relaxed) {
                    spin_loop();
                }
            }
            KernelAllocatorGuard { allocator: self }
        }

        /// See [`crate::heap_growth`].
        fn allocate(&self, bytes: usize, allocate: impl FnMut(&mut Dlmalloc<KernelPages>) -> *mut u8) -> *mut u8 {
            let _guard = self.lock();
            let allocation = self.allocate_locked(bytes, allocate);
            if !allocation.is_null() {
                crate::kernel_memory::count_use(chunk(bytes), 0);
            }
            allocation
        }

        fn allocate_locked(&self, bytes: usize, mut allocate: impl FnMut(&mut Dlmalloc<KernelPages>) -> *mut u8) -> *mut u8 {
            // SAFETY: the caller's guard serializes every access.
            let allocator = unsafe { &mut *self.allocator.get() };
            let most = runtime_core::computer_start::kernel_pages();
            if let Some((times, pages)) = crate::heap_growth::pieces(bytes, crate::memory_grow::pages, most) {
                MOST_PAGES.store(pages, Ordering::Relaxed);
                let result = (0..times).map(|_| allocate(allocator)).find(|result| !result.is_null());
                MOST_PAGES.store(usize::MAX, Ordering::Relaxed);
                if let Some(result) = result {
                    return result;
                }
            }
            allocate(allocator)
        }
    }

    // SAFETY: every access to the UnsafeCell is serialized by `locked`.
    unsafe impl Sync for KernelAllocator {}

    struct KernelAllocatorGuard<'a> {
        allocator: &'a KernelAllocator,
    }

    impl Drop for KernelAllocatorGuard<'_> {
        fn drop(&mut self) {
            self.allocator.locked.store(false, Ordering::Release);
        }
    }

    /// What dlmalloc takes from the heap for `size` bytes: two words' multiple
    /// that also holds the word before it.
    const fn chunk(size: usize) -> usize {
        const WORD: usize = size_of::<usize>();
        let bytes = size.saturating_add(3 * WORD - 1) & !(2 * WORD - 1);
        if bytes < 4 * WORD { 4 * WORD } else { bytes }
    }

    unsafe impl GlobalAlloc for KernelAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            self.allocate(layout.size(), |allocator| unsafe { allocator.malloc(layout.size(), layout.align()) })
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            let _guard = self.lock();
            unsafe {
                (&mut *self.allocator.get()).free(ptr, layout.size(), layout.align());
            }
            crate::kernel_memory::count_use(0, chunk(layout.size()));
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            self.allocate(layout.size(), |allocator| unsafe { allocator.calloc(layout.size(), layout.align()) })
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let _guard = self.lock();
            let moved = unsafe {
                (&mut *self.allocator.get()).realloc(ptr, layout.size(), layout.align(), new_size)
            };
            if !moved.is_null() {
                crate::kernel_memory::count_use(chunk(new_size), chunk(layout.size()));
            }
            moved
        }
    }

    #[global_allocator]
    static ALLOC: KernelAllocator = KernelAllocator::new();

    #[panic_handler]
    fn panic(_info: &core::panic::PanicInfo) -> ! {
        unsafe { core::hint::unreachable_unchecked() }
    }
}

/// Source-shape guards for `wasm_api.rs`, the Wasm FFI shell. These assert
/// properties of the shell source text, so they live with the shell rather
/// than in the runtime-core modules they were split out of.
#[cfg(test)]
mod wasm_api_source_guards {
    use alloc::vec::Vec;

    /// `wasm_api.rs` is compiled only for Wasm targets, so `channel_kgpu`
    /// cannot run in a native test. Its behavior lives in
    /// `ProcessTable::kgpu_request`, whose tests in `runtime_core::dri::kgpu`
    /// model the host transport (including the EAGAIN re-execution of a
    /// submission that meets a full outbox). This guard pins the glue those
    /// tests rely on: request 605 reaches that one entry with the staged
    /// argument, `size` and `op`; its outcome is reported like every other
    /// park; and the kgpu settle runs in both drains that decide parks.
    #[test]
    fn kgpu_requests_reach_the_tested_device_entry() {
        let source = include_str!("wasm_api.rs");
        let arm = "kandelo_shared::extension_requests::KGPU_V2 => {\n            channel_kgpu(channel_mut_ptr!(0, u8), a2, a3)\n        }";
        assert_eq!(source.matches(arm).count(), 1, "the KGPU_V2 arm changed");
        let start = source.find("fn channel_kgpu(").expect("channel_kgpu");
        let body = &source[start..start + source[start..].find("\n}\n").expect("end")];
        for required in [
            "op_arg_size_v2(op)",
            "table.kgpu_request(&mut host, task.pid, task.tid, op, arg)",
            "report_park(outcome)",
        ] {
            assert!(body.contains(required), "channel_kgpu lost `{required}`");
        }
        // The device alone decides; the glue must not park or answer itself.
        assert!(!body.contains("wait_park::"), "channel_kgpu parks on its own");
        for drain in ["    settle_retry_waits(None);\n", "    settle_retry_waits(now);\n"] {
            assert_eq!(
                source.matches(&alloc::format!("{drain}    settle_kgpu_waits();")).count(),
                1,
                "both wake-event and wait-completion drains must settle kgpu waits"
            );
        }
    }

    /// `kandelo.kgpu.v1` was retired by the Rust GPU switch: request 604
    /// has no arm, so it falls to the dispatcher's ENOSYS like any
    /// unassigned request, and its number is never reused.
    #[test]
    fn v1_request_is_unknown() {
        let source = include_str!("wasm_api.rs");
        assert!(!source.contains("extension_requests::KGPU_V1"), "request 604 still has an arm");
        let shared = include_str!("../../shared/src/lib.rs");
        assert!(!shared.contains("pub const KGPU_V1"), "request 604 is named again");
    }

    /// A non-blocking kgpu submit's EAGAIN is final (`FINAL_EAGAIN_ERRNO`):
    /// the dispatch boundary takes the decision every entry, before the
    /// parked-result check, so it can never leak into a later entry.
    #[test]
    fn channel_dispatch_reports_a_final_eagain() {
        let source = include_str!("wasm_api.rs");
        let start = source.find("fn dispatch_request<").expect("dispatch boundary");
        let body = &source[start..start + source[start..].find("\n}\n").expect("end")];
        let take = body.find("crate::wait_park::take_eagain_final()").expect("the boundary takes the decision");
        let parked = body.find("if outcome.channel_errno == kandelo_shared::wait_completion_wire::PARKED_ERRNO").expect("park check");
        assert!(take < parked);
        assert!(body.contains("outcome.channel_errno = kandelo_shared::wait_completion_wire::FINAL_EAGAIN_ERRNO;"));
    }

    /// A blocking atomic commit parks its caller, so the dispatch must
    /// queue its display records before writing back the parked result.
    /// The host skips its wake-event drain for that result.
    #[test]
    fn channel_dispatch_queues_noted_kgpu_display_records() {
        let source = include_str!("wasm_api.rs");
        let start = source.find("fn dispatch_request<").expect("dispatch boundary");
        let dispatch = &source[start..start + source[start..].find("\n}\n").expect("end")];
        let call = dispatch
            .find("dispatch_channel_result(syscall_nr, args, scratch_region)")
            .expect("dispatch the request");
        let finish = dispatch
            .find("    finish_channel_dispatch(has_task_binding);\n    outcome")
            .expect("finish dispatch for parked and completed requests, as the last step");
        assert!(call < finish, "finish after the call");

        // Every transport answers from `dispatch_request`, so the finish runs
        // before the reply is written: here, and in the in-thread kernel.
        let start = source.find("fn handle_owned_channel_allocation(").expect("channel transport");
        let transport = &source[start..start + source[start..].find("\n}\n").expect("end")];
        let run = transport.find("dispatch_request::<false>(").expect("run the request");
        let reply = transport
            .find("copy_from_slice(&outcome.channel_result.to_le_bytes())")
            .expect("write the channel reply");
        assert!(run < reply, "finish between the call and its reply");
        // Its definition and `dispatch_request`'s call are the only uses.
        assert_eq!(source.matches("dispatch_channel_result(").count(), 2);
        assert!(!include_str!("wasm_api/direct.rs").contains("dispatch_channel_result("));

        let start = source.find("fn finish_channel_dispatch(").expect("dispatch cleanup");
        let body = &source[start..start + source[start..].find("\n}\n").expect("end")];
        assert!(body.trim_end().ends_with("    finish_leftovers();"), "the dispatch ends with the cleanup");
        let start = source.find("fn finish_leftovers() {").expect("cleanup");
        let body = &source[start..start + source[start..].find("\n}\n").expect("end")];
        // The kernel Worker's part, behind what a program's own Worker does.
        let body = &body[body.find("        return;\n").expect("only the kernel Worker goes on")..];
        let release = body.find("    release_orphaned_ofd_locks();\n").expect("cleanup after the call");
        let queue = body.find("    queue_noted_kgpu_display();").expect("queue noted display records");
        assert!(queue > release, "queue after dispatch cleanup");
        assert_eq!(source.matches("table.kgpu_queue_noted_display(&WasmHostIO);").count(), 1);
        // Follow-up R1: the ordinary system call pays the lock-free flag's
        // load, and takes the kernel lock only when a record was noted.
        let helper = source.find("fn queue_noted_kgpu_display() {").expect("helper");
        let helper = &source[helper..helper + source[helper..].find("\n}\n").expect("end")];
        let gate = helper.find("if !crate::dri::kgpu::take_display_noted() {").expect("flag gate");
        let lock = helper.find("GklGuard::acquire()").expect("lock");
        assert!(gate < lock, "the flag is read before the kernel lock is taken");
    }

    #[test]
    fn raw_channel_pointer_allowlist_contains_only_process_addresses() {
        let dispatcher = include_str!("wasm_api.rs");
        let channel_dispatch_source = dispatcher
            .split("#[cfg(test)]\nmod channel_pointer_tests")
            .next()
            .expect("channel pointer test boundary disappeared");

        assert!(
            !dispatcher.contains("channel_pointer!("),
            "ambiguous raw channel pointer bypasses the scratch proof"
        );

        // Pin every remaining direct widened-pointer normalization site in the
        // channel dispatcher. Command-dependent SEMCTL buffers must go through
        // the named allocation-start/range proof rather than adding another
        // raw `checked_channel_pointer(args[..])` call.
        for context in [
            "fn checked_channel_pointer(raw: i64) -> Result<usize, Errno> {",
            "checked_channel_pointer(channel_scalar::process_address_argument(",
        ] {
            assert_eq!(
                channel_dispatch_source.matches(context).count(),
                1,
                "reviewed direct channel-pointer context changed:\n{context}"
            );
        }
        assert_eq!(
            channel_dispatch_source
                .matches("checked_channel_pointer(")
                .count(),
            2,
            "review every new direct widened-channel pointer conversion"
        );
        // The SysV IPC control buffers used to be command-dependent SCRATCH
        // ranges, each proved here against the allocation start. They are now
        // kernel-dereferenced GUEST addresses, so the proof that matters moved
        // with them: `guest_address!` never yields a kernel pointer, and the
        // only thing it can be handed to is a cross-memory primitive that
        // bounds the range against the target process's own memory. Pin that
        // no command-dependent scratch-start proof remains, because no
        // command-dependent scratch range does.
        assert_eq!(
            channel_dispatch_source
                .matches("checked_channel_scratch_start_range(")
                .count(),
            0,
            "a command-dependent scratch range came back; review its proof"
        );
        // A guest address borrowed as kernel memory would read or write the
        // KERNEL's own address space at a caller-chosen offset.
        assert!(
            !channel_dispatch_source.contains("from_raw_parts(guest_address!(")
                && !channel_dispatch_source.contains("from_raw_parts_mut(guest_address!("),
            "a guest address was borrowed as kernel memory"
        );

        // WHY: a count alone lets a newly added raw pointer hide behind removal
        // of an existing use. Pin each reviewed process-address context, then
        // also pin the total so every addition, removal, or relocation requires
        // an explicit ownership review.
        let reviewed_process_address_contexts = [
            (
                "47 => mapping_calls::munmap(process_address!(0), process_size!(1)), // SYS_MUNMAP",
                1,
            ),
            (
                "49 => mapping_calls::mprotect(process_address!(0), memory_length!(1), a3 as u32), // SYS_MPROTECT",
                1,
            ),
            (
                "128 => kernel_madvise(process_address!(0), memory_length!(1), a3 as u32), // SYS_MADVISE",
                1,
            ),
            (
                "203 => kernel_set_tid_address(process_address!(0)), // SYS_SET_TID_ADDRESS",
                1,
            ),
            (
                "261 => kernel_set_robust_list(process_address!(0), process_size!(1)), // SYS_SET_ROBUST_LIST",
                1,
            ),
            (
                "262 => kernel_get_robust_list(a1 as u32, process_address!(1), process_address!(2)), // SYS_GET_ROBUST_LIST",
                2,
            ),
            (
                r#"let shmaddr = process_address!(0);
            kernel_ipc_shmdt_addr(shmaddr)"#,
                1,
            ),
            (
                r#"279..=281 => {
            let (addr, len) = (process_address!(0), memory_length!(1));"#,
                1,
            ),
            (
                "278 => mapping_calls::msync(process_address!(0), memory_length!(1), a3 as u32), // SYS_MSYNC",
                1,
            ),
        ];

        let mut reviewed_uses = 0;
        for (context, expected_uses) in reviewed_process_address_contexts {
            assert_eq!(
                dispatcher.matches(context).count(),
                1,
                "reviewed raw process-address context changed:\n{context}"
            );
            reviewed_uses += expected_uses;
        }
        assert_eq!(
            dispatcher.matches("process_address!(").count(),
            reviewed_uses,
            "review every new raw process-address use; scratch must use a validated pointer macro"
        );
    }

    #[test]
    fn variable_io_adapters_are_not_public_bare_pointer_exports() {
        let wasm_api = include_str!("wasm_api.rs");
        for removed_function in [
            "fn kernel_read(",
            "fn kernel_write(",
            "fn kernel_pread(",
            "fn kernel_pwrite(",
            "fn kernel_readv(",
            "fn kernel_writev(",
            "fn kernel_preadv(",
            "fn kernel_pwritev(",
            "fn kernel_prepare_write_operation(",
        ] {
            assert!(
                !wasm_api.contains(removed_function),
                "variable I/O regained a pointer-only public adapter: {removed_function}",
            );
        }
        for required_private_adapter in [
            "fn channel_read(",
            "fn channel_write(",
            "fn channel_pread(",
            "fn channel_pwrite(",
            "fn channel_readv(",
            "fn channel_writev(",
            "fn channel_preadv(",
            "fn channel_pwritev(",
        ] {
            assert!(
                wasm_api.contains(required_private_adapter),
                "bounded private adapter disappeared: {required_private_adapter}",
            );
        }
    }

    /// The channel's sixth argument slot belongs to the caller.
    ///
    /// It used to carry the calling process's pointer width, written there by
    /// the host on every call that needed a caller-native layout. Eleven
    /// dispatch arms read it back as `args[5]` WITHOUT naming any constant --
    /// no grep for the feature's name could see them -- which is exactly how a
    /// reader of a retired convention survives a migration and starts reading
    /// the caller's real argument as a data model.
    ///
    /// The width is registered per process now. The dispatcher reads it once,
    /// into `caller_pointer_width`, and every caller-native decision names
    /// that. The scalar alias `a6` handles 32-bit arguments such as
    /// `preadv2` and `pwritev2` flags. The `epoll_pwait` arm passes its
    /// signal-mask size through at full width so a wasm64 caller cannot
    /// have an invalid size truncated into a valid one. The psync request
    /// validates its reserved sixth argument at full width.
    #[test]
    fn wasm_api_reads_the_sixth_slot_only_as_the_callers_own_argument() {
        let wasm_api_source = include_str!("wasm_api.rs");
        let uses: Vec<&str> = wasm_api_source
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//"))
            .filter(|line| line.contains("args[5]"))
            .collect();
        assert_eq!(
            uses,
            [
                "let a6 = args[5] as i32;",
                concat!(
                    "241 => channel_epoll_pwait(a1, args[1] as u64, a3, a4, ",
                    "args[4] as u64, args[5] as u64),"
                ),
                "if args[5] != 0 { return Err(Errno::EINVAL); }",
            ],
            "args[5] is the caller's own sixth argument; read the caller's \
             data model from `caller_pointer_width` instead",
        );
    }

    /// A channel request must never end in a trap: the kernel answers it with
    /// a result or an errno, whatever state the calling task is in.
    ///
    /// Until 2026-09-26 the dispatcher's `SYS_EXIT`/`SYS_EXIT_GROUP` arms
    /// called `-> !` wrappers ending in `unreachable_unchecked()`. Every
    /// `exit_group` a host forwarded to `kernel_handle_channel` therefore
    /// trapped the kernel mid-dispatch (host-wasmtime forwarded every one, and
    /// a pthread's made its pump fail). Two properties pin the fix, because
    /// either alone can be regained silently:
    ///
    /// - nothing reachable from the channel dispatcher calls a diverging
    ///   (`-> !`) function of this file; and
    /// - this file contains no `unreachable_unchecked()`, whose reachability is
    ///   undefined behaviour rather than a trap.
    #[test]
    fn channel_dispatch_never_calls_a_diverging_function() {
        let source = include_str!("wasm_api.rs");
        let start = source
            .find("fn dispatch_request<")
            .expect("channel dispatcher start");
        let end = source[start..]
            .find("\n// ---------------------------------------------------------------------------\n// SysV IPC kernel exports")
            .expect("channel dispatcher end");
        let dispatcher = &source[start..start + end];

        let diverging: Vec<&str> = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| line.contains(") -> ! {"))
            .filter_map(|line| {
                let after_fn = line.split("fn ").nth(1)?;
                after_fn.split('(').next()
            })
            .collect();
        // `kernel_exit` is the guest-facing `_Noreturn` import shape and must
        // stay diverging; finding it proves this scan can see one.
        assert!(
            diverging.contains(&"kernel_exit"),
            "the diverging-function scan found none: {diverging:?}"
        );
        for name in &diverging {
            assert!(
                !dispatcher.contains(&alloc::format!("{name}(")),
                "the channel dispatcher calls the diverging `{name}`; a channel \
                 request must return a result or an errno, never trap"
            );
        }
        let unchecked: Vec<&str> = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| line.contains(concat!("unreachable", "_unchecked")))
            .collect();
        assert!(
            unchecked.is_empty(),
            "wasm_api.rs reached for `unreachable_unchecked`; use a defined trap: {unchecked:?}"
        );
    }

    #[test]
    fn wasm_api_avoids_direct_current_tid_lookup() {
        let direct_lookup = concat!("crate::process_table::", "current_tid()");
        let wasm_api_source = include_str!("wasm_api.rs");
        assert!(!wasm_api_source.contains(direct_lookup));
    }
}
