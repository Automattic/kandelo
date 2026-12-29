//! The reader as a Wasm module, for hosts that cannot link the crate.
//!
//! The kernel builds and embeds it (`crates/kernel/build/private_module.rs`);
//! the names and limits are `wasm_posix_shared::wasm_reader`. It imports:
//!
//! - `env.memory`: its private memory.
//! - `env.wr_read(offset, length, destination) -> i32`: copy bytes of the
//!   file to `destination` in that memory; 0 on success.
//!
//! It exports, all parameters and results i32:
//!
//! - `wr_version()`: the interface version.
//! - `wr_contract()`: where the host puts the 32 bytes of the kernel's ABI
//!   contract.
//! - `wr_program(length, stamped)`: read a program of `length` bytes and judge
//!   it as the kernel does before `exec`, with the contract unless `stamped`
//!   is 0. Returns the length of the facts (`host_facts::judge`). A file that
//!   is no program is a failure in them.
//! - `wr_facts()`: where they are.
//! - `wr_library(length, loader)`: read a shared library of `length` bytes for
//!   a program that brings the library loader of version `loader`. Returns the
//!   length of its facts (`library::Library::facts`), or of
//!   `{"error":"why it is no library"}`.
//! - `wr_record()` and `wr_record_length()`: the record that libc reads of it.
//!   The length is a negative errno for a library that libc cannot map.
//!
//! For programs that capture their own stack (`kandelo.stack.v1`, `.v2`), in an
//! instance that serves the whole computer:
//!
//! - `wr_debug(length)`: read what a program of `length` bytes says of its
//!   functions and lines, and keep it instead of the last program's. 0, or -1 if it cannot be read.
//! - `wr_text(length)`: where the host puts that many bytes of UTF-8, the
//!   engine's text of the stack.
//! - `wr_stack(length, known, version, capacity, maximum)`: make the packet of
//!   that text for the program, in `version` 1 or 2, of at most `capacity` bytes
//!   and `maximum` frames. `known` is 0 while a frame can be of a library.
//!   Returns the packet's length, or 0 if the text is no UTF-8; the packet is at
//!   `wr_record()`.
#![cfg_attr(target_arch = "wasm32", no_std)]
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    panic!("the Wasm reader module must be built for wasm32");
}

#[cfg(target_arch = "wasm32")]
mod module {
    extern crate alloc;
    use alloc::string::String;
    use core::{
        alloc::{GlobalAlloc, Layout},
        cell::UnsafeCell,
    };
    use alloc::vec::Vec;
    use wasm_artifact::{FactsError, condense::{Source, condense}, host_facts, library};
    use wasm_debug_info::{Capture, DebugInfo, Limits, capture};
    use wasm_posix_shared::{Errno, wasm_reader as abi};

    // The name must equal `abi::IMPORT_READ`; the kernel build checks it.
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        #[link_name = "wr_read"]
        fn host_read(offset: u32, length: u32, destination: *mut u8) -> i32;
    }

    struct Host {
        length: usize,
    }

    const UNREADABLE: &str = "the host could not read the file";

    impl Host {
        fn fill(&self, offset: usize, out: &mut [u8]) -> bool {
            // SAFETY: the host writes exactly `out.len()` bytes into `out`.
            unsafe { host_read(offset as u32, out.len() as u32, out.as_mut_ptr()) == 0 }
        }
    }

    impl Source for Host {
        fn len(&self) -> usize {
            self.length
        }

        fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), FactsError> {
            self.fill(offset, out).then_some(()).ok_or_else(|| FactsError(UNREADABLE.into()))
        }
    }

    impl wasm_debug_info::Source for Host {
        fn len(&self) -> usize {
            self.length
        }

        fn read(&self, offset: usize, out: &mut [u8]) -> anyhow::Result<()> {
            self.fill(offset, out).then_some(()).ok_or_else(|| anyhow::anyhow!(UNREADABLE))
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

    static CONTRACT: State<[u8; 32]> = State(UnsafeCell::new([0; 32]));
    static FACTS: State<String> = State(UnsafeCell::new(String::new()));
    static RECORD: State<Result<Vec<u8>, library::Refusal>> = State(UnsafeCell::new(Ok(Vec::new())));

    static DEBUG: State<Option<DebugInfo>> = State(UnsafeCell::new(None));
    static TEXT: State<Vec<u8>> = State(UnsafeCell::new(Vec::new()));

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
        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            unsafe { (*self.0.get()).realloc(pointer, layout.size(), layout.align(), size) }
        }
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        core::arch::wasm32::unreachable()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_version() -> u32 {
        abi::VERSION
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_contract() -> usize {
        CONTRACT.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_program(length: usize, stamped: u32) -> usize {
        let contract = (stamped != 0).then(|| &CONTRACT.get()[..]);
        *FACTS.get() = condense(&Host { length })
            .map(|module| host_facts::judge(&module, contract))
            .unwrap_or_else(host_facts::refused);
        FACTS.get().len()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_library(length: usize, loader: u32) -> usize {
        // Free what is left of the library before.
        (*FACTS.get(), *RECORD.get()) = (String::new(), Ok(Vec::new()));
        (*FACTS.get(), *RECORD.get()) = match library::read(&Host { length }, loader as u8) {
            Ok(library) => (library.facts, library.record),
            Err(error) => (host_facts::error(&error), Err(library::Refusal::Invalid)),
        };
        FACTS.get().len()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_record() -> usize {
        RECORD.get().as_ref().map_or(0, |record| record.as_ptr() as usize)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_record_length() -> i32 {
        match RECORD.get() {
            Ok(record) => record.len() as i32,
            Err(library::Refusal::Invalid) => -(Errno::EINVAL as i32),
            Err(library::Refusal::NotExecutable) => -(Errno::ENOEXEC as i32),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_debug(length: usize) -> i32 {
        // First free what there is of the last program.
        *DEBUG.get() = None;
        *DEBUG.get() = DebugInfo::read(&Host { length }, Limits::default()).ok();
        if DEBUG.get().is_some() { 0 } else { -1 }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_text(length: usize) -> usize {
        TEXT.get().clear();
        TEXT.get().resize(length, 0);
        TEXT.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_stack(length: usize, known: u32, version: u32, capacity: usize, maximum: usize) -> usize {
        let Some(Ok(text)) = TEXT.get().get(..length).map(core::str::from_utf8) else { return 0 };
        let packet = capture(Capture {
            text,
            module: DEBUG.get().as_ref().filter(|_| known != 0),
            inlined: version != 1,
            capacity,
            maximum_frames: maximum,
        });
        let length = packet.len();
        *RECORD.get() = Ok(packet);
        length
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn wr_facts() -> usize {
        FACTS.get().as_ptr() as usize
    }
}
