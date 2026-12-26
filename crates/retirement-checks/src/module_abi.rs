//! The rewriter as a Wasm module, for hosts that cannot link the crate.
//!
//! The kernel builds and embeds it (`crates/kernel/build/
//! private_module.rs`); the names and limits are
//! `wasm_posix_shared::retirement::module`. It imports:
//!
//! - `env.memory`: its private memory.
//! - `env.rc_read(offset, length, destination) -> i32`: copy the program's
//!   bytes to `destination` in that memory; 0 on success.
//! - `env.rc_write(source, length) -> i32`: append bytes of that memory to
//!   the output; 0 on success.
//!
//! It exports, all parameters and results i32:
//!
//! - `rc_version()`: the interface version.
//! - `rc_plan(length, base, address_low, address_high)`: read the program,
//!   `length` bytes, and decide where its checks go. `base` is one of the
//!   `BASE_*` constants; the address is the channel's, for `BASE_ADDRESS`. Returns a
//!   `PLAN_*` constant, or a negative number on failure.
//! - `rc_output_length()`: the output's length, after `PLAN_REWRITE`.
//! - `rc_skipped()`: functions left without checks they need.
//! - `rc_emit()`: write the output through `rc_write` and drop the plan;
//!   0 on success.
//! - `rc_error()` and `rc_error_length()`: the last failure's message.
#![cfg_attr(target_arch = "wasm32", no_std)]
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    panic!("the retirement checks module must be built for wasm32");
}

#[cfg(target_arch = "wasm32")]
mod module {
    extern crate alloc;
    use alloc::{format, string::String};
    use core::{
        alloc::{GlobalAlloc, Layout},
        cell::UnsafeCell,
    };
    use retirement_checks::{Base, Plan, Sink, Skip, Source};
    use wasm_posix_shared::retirement::module as abi;

    // The names must equal `abi::IMPORT_READ` and `abi::IMPORT_WRITE`; the
    // kernel build checks them.
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        #[link_name = "rc_read"]
        fn host_read(offset: u32, length: u32, destination: *mut u8) -> i32;
        #[link_name = "rc_write"]
        fn host_write(source: *const u8, length: u32) -> i32;
    }

    struct Host {
        length: usize,
    }

    impl Source for Host {
        fn len(&self) -> usize {
            self.length
        }

        fn read(&self, offset: usize, out: &mut [u8]) -> anyhow::Result<()> {
            // SAFETY: the host writes exactly `out.len()` bytes into `out`.
            let status = unsafe { host_read(offset as u32, out.len() as u32, out.as_mut_ptr()) };
            anyhow::ensure!(status == 0, "the host could not read the program");
            Ok(())
        }
    }

    impl Sink for Host {
        fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
            // SAFETY: the host only reads `bytes`.
            let status = unsafe { host_write(bytes.as_ptr(), bytes.len() as u32) };
            anyhow::ensure!(status == 0, "the host could not take the output");
            Ok(())
        }
    }

    struct State<Value>(UnsafeCell<Value>);
    unsafe impl<Value> Sync for State<Value> {}
    impl<Value> State<Value> {
        // SAFETY: the module is single-threaded and no export re-enters
        // another, so at most one reference to each state is live.
        #[allow(clippy::mut_from_ref)]
        fn get(&self) -> &mut Value {
            unsafe { &mut *self.0.get() }
        }
    }

    static PLAN: State<Option<(usize, Plan)>> = State(UnsafeCell::new(None));
    static ERROR: State<String> = State(UnsafeCell::new(String::new()));

    struct Allocator(UnsafeCell<dlmalloc::Dlmalloc>);
    unsafe impl Sync for Allocator {}
    #[global_allocator]
    static ALLOCATOR: Allocator = Allocator(UnsafeCell::new(dlmalloc::Dlmalloc::new()));
    unsafe impl GlobalAlloc for Allocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            unsafe { (*self.0.get()).malloc(layout.size(), layout.align()) }
        }
        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { (*self.0.get()).free(pointer, layout.size(), layout.align()) }
        }
        // The plan's lists grow to megabytes; let them grow in place.
        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            unsafe { (*self.0.get()).realloc(pointer, layout.size(), layout.align(), size) }
        }
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        core::arch::wasm32::unreachable()
    }

    fn fail(error: anyhow::Error) -> i32 {
        *ERROR.get() = format!("{error:#}");
        -1
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_version() -> u32 {
        abi::VERSION
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_plan(length: usize, base: u32, low: u32, high: u32) -> i32 {
        *PLAN.get() = None;
        let memory64 = base & abi::BASE_MEMORY64 != 0;
        let channel = u64::from(high) << 32 | u64::from(low);
        let base = match base & !abi::BASE_MEMORY64 {
            abi::BASE_CHANNEL_GLOBAL => Base::ChannelGlobal,
            abi::BASE_ADDRESS => Base::Address { channel, memory64 },
            abi::BASE_IMPORT => Base::Import { memory64 },
            _ => return fail(anyhow::Error::msg("unknown base")),
        };
        match Plan::new(&Host { length }, &base) {
            Ok(Ok(plan)) => {
                *PLAN.get() = Some((length, plan));
                abi::PLAN_REWRITE
            }
            Ok(Err(Skip::NoChannelBase)) => abi::PLAN_NO_CHANNEL_BASE,
            Ok(Err(Skip::Grouped)) => abi::PLAN_GROUPED,
            Ok(Err(Skip::Nothing)) => abi::PLAN_NOTHING,
            Err(error) => fail(error),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_output_length() -> usize {
        PLAN.get()
            .as_ref()
            .map_or(0, |(_, plan)| plan.output_length())
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_skipped() -> usize {
        PLAN.get().as_ref().map_or(0, |(_, plan)| plan.skipped())
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_emit() -> i32 {
        let Some((length, plan)) = PLAN.get().take() else {
            return fail(anyhow::Error::msg("there is no plan"));
        };
        match plan.write(&Host { length }, &mut Host { length }) {
            Ok(()) => 0,
            Err(error) => fail(error),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_error() -> usize {
        ERROR.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rc_error_length() -> usize {
        ERROR.get().len()
    }
}
