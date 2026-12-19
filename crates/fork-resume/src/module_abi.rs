//! The generator as a Wasm module, for hosts that cannot link the crate.
//!
//! WHY a Wasm module: the JavaScript hosts run the same Rust generator in
//! each process worker, synchronously, at the moment a fork child or parent
//! resumes. The module imports only its private memory (`env.memory`) and
//! keeps one program per instance.
//!
//! The kernel builds and embeds this module (`crates/kernel/build/
//! fork_resume.rs`); the names and limits are
//! `wasm_posix_program_abi::abi::WPK_FORK_RESUME_MODULE_*`. Interface
//! version 1, all integers little-endian:
//!
//! - `fr_version() -> u32`: the interface version.
//! - `fr_program(length) -> pointer`: room for the program bytes, once per
//!   instance; 0 if it was already called or cannot be allocated.
//! - `fr_load() -> i32`: parse and validate the program written there; the
//!   activation count, or negative on failure.
//! - `fr_sites(count) -> pointer`: room for `count` sites, each the
//!   activation ordinal u32 and the call ordinal u32, outermost frame first;
//!   0 on failure.
//! - `fr_generate(count, leaf) -> i32`: generate for the sites written
//!   there, with the leaf thunk when `leaf` is nonzero. On success the
//!   output length; negative on failure.
//! - `fr_output() -> pointer`: the output: the module length u32, the module
//!   bytes, then for each resume-table slot (one per site, then the leaf
//!   thunk when requested) the export name's length u32 and its UTF-8
//!   bytes.
//! - `fr_error() -> pointer` and `fr_error_length() -> u32`: the last
//!   failure's message.
#![cfg_attr(target_arch = "wasm32", no_std)]
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    panic!("the fork resume module must be built for wasm32");
}

#[cfg(target_arch = "wasm32")]
mod module {
    extern crate alloc;
    use alloc::{format, string::String, vec::Vec};
    use core::{
        alloc::{GlobalAlloc, Layout},
        cell::UnsafeCell,
    };
    use fork_resume::{Program, Site, generate};
    use wasm_posix_program_abi::abi;

    const VERSION: u32 = abi::WPK_FORK_RESUME_MODULE_VERSION;
    /// Larger than any program Kandelo ships (CPython is 13 MB instrumented).
    const MAX_PROGRAM: usize = 256 * 1024 * 1024;
    /// A saved stack deeper than this is not a real fork.
    const MAX_SITES: usize = 1 << 20;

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

    static BYTES: State<Option<&'static mut [u8]>> = State(UnsafeCell::new(None));
    static PROGRAM: State<Option<Program<'static>>> = State(UnsafeCell::new(None));
    static SITES: State<Vec<u8>> = State(UnsafeCell::new(Vec::new()));
    static OUTPUT: State<Vec<u8>> = State(UnsafeCell::new(Vec::new()));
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
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        core::arch::wasm32::unreachable()
    }

    fn fail(message: String) -> i32 {
        *ERROR.get() = message;
        -1
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_version() -> u32 {
        VERSION
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_program(length: usize) -> usize {
        if BYTES.get().is_some() || !(8..=MAX_PROGRAM).contains(&length) {
            return 0;
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(length).is_err() {
            return 0;
        }
        bytes.resize(length, 0);
        let bytes = bytes.leak();
        let pointer = bytes.as_mut_ptr() as usize;
        *BYTES.get() = Some(bytes);
        pointer
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_load() -> i32 {
        if PROGRAM.get().is_some() {
            return fail(String::from("the program is already loaded"));
        }
        let Some(bytes) = BYTES.get().as_deref() else {
            return fail(String::from("fr_program was not called"));
        };
        // SAFETY: the buffer was leaked, and no export hands out a mutable
        // view of it after loading.
        let bytes: &'static [u8] =
            unsafe { core::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
        match Program::parse(bytes) {
            Ok(program) => {
                let count = program.activation_count();
                *PROGRAM.get() = Some(program);
                i32::try_from(count).unwrap_or(i32::MAX)
            }
            Err(error) => fail(format!("{error:#}")),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_sites(count: usize) -> usize {
        if count == 0 || count > MAX_SITES {
            return 0;
        }
        let sites = SITES.get();
        sites.clear();
        if sites.try_reserve_exact(count * 8).is_err() {
            return 0;
        }
        sites.resize(count * 8, 0);
        sites.as_mut_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_generate(count: usize, leaf: u32) -> i32 {
        let Some(program) = PROGRAM.get().as_ref() else {
            return fail(String::from("fr_load did not succeed"));
        };
        let raw = SITES.get();
        if count == 0 || raw.len() != count * 8 {
            return fail(format!("fr_generate({count}) does not match fr_sites"));
        }
        let word = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let sites: Vec<Site> = (0..count)
            .map(|index| Site {
                ordinal: word(index * 8),
                call: word(index * 8 + 4),
            })
            .collect();
        let generated = match generate(program, &sites, leaf != 0) {
            Ok(generated) => generated,
            Err(error) => return fail(format!("{error:#}")),
        };
        let output = OUTPUT.get();
        output.clear();
        let mut put = |bytes: &[u8]| {
            output.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            output.extend_from_slice(bytes);
        };
        put(&generated.bytes);
        for name in &generated.exports {
            put(name.as_bytes());
        }
        if leaf != 0 {
            put(abi::WPK_FORK_RESUME_GENERATED_LEAF_EXPORT.as_bytes());
        }
        i32::try_from(output.len()).unwrap_or_else(|_| fail(String::from("output too large")))
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_output() -> usize {
        OUTPUT.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_error() -> usize {
        ERROR.get().as_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn fr_error_length() -> u32 {
        ERROR.get().len() as u32
    }
}
