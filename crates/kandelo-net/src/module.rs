//! The gateway as a Wasm module, for hosts that cannot link the crate.
//!
//! The kernel builds and embeds it (`crates/kernel/build/private_module.rs`);
//! its names and limits are `wasm_posix_shared::net_gateway`. All integers
//! are 32 bits, and records are those of `kandelo_net::fields`.
//!
//! It imports `env.memory`, its private memory, and from `env` what
//! `gateway::Host` describes; the results are ignored, and none may call the
//! module back before it returns:
//!
//! - `gn_fetch(id, flags, pointer, length)`: `FETCH_*` flags, and a record of
//!   the method, the address, the number of headers, each header's name and
//!   value, and the body if `FETCH_BODY` is set.
//! - `gn_read(id)`, `gn_cancel(id)`, `gn_changed(connection)`.
//! - `gn_diagnostic(pointer, length)`: the text.
//! - `gn_random(pointer, length)`: fills that range with random bytes.
//!
//! Bytes go in through a buffer: `gn_input(length)` makes room for them and
//! says where (0 if there is none), and the next call that takes a length
//! reads them from there. What `gn_receive`, `gn_configure` and
//! `gn_certificate` hand out is at `gn_output()`.
//!
//! - `gn_configure(length)`: a record of the request limit in bytes, the
//!   number of aliases, each alias's name and address, and then, if there is
//!   a CORS proxy, its address, whether it may omit headers from an anonymous
//!   GET (0 or 1), its range alias (empty if none), the number of allowed
//!   header names, and those. 0, or the length of the message that says what
//!   is wrong with it.
//! - `gn_certificate()`: the length of the certificate that programs have to
//!   trust, as text.
//! - `gn_connect(connection, port, length)`: the host's name. 0, or a negative
//!   errno.
//! - `gn_send(connection, length)`, `gn_receive(connection, room, peek)`: a
//!   byte count, or a negative errno.
//! - `gn_readiness(connection)`: `net_readiness` facts, or a negative errno.
//! - `gn_close(connection, reset)`.
//! - `gn_response(id, status, has_body, length)`: a record of the reason, the
//!   number of headers, and each header's name and value.
//! - `gn_body(id, length)`, `gn_end(id)`, `gn_failed(id, length)`: the last
//!   takes the reason as text.
#![cfg_attr(target_arch = "wasm32", no_std)]
#![cfg_attr(target_arch = "wasm32", no_main)]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    panic!("the network gateway module must be built for wasm32");
}

#[cfg(target_arch = "wasm32")]
mod module {
    extern crate alloc;
    use alloc::{collections::BTreeMap, string::String, vec::Vec};
    use core::{
        alloc::{GlobalAlloc, Layout},
        cell::UnsafeCell,
    };
    use kandelo_net::{
        fields::{Reader, Writer},
        gateway::{Fetch, Gateway, Host},
        http::Header,
        proxy::Config,
    };
    use wasm_posix_shared::{Errno, net_gateway as abi};

    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn gn_fetch(id: u32, flags: u32, record: *const u8, length: usize) -> i32;
        fn gn_read(id: u32) -> i32;
        fn gn_cancel(id: u32) -> i32;
        fn gn_changed(connection: u32) -> i32;
        fn gn_diagnostic(text: *const u8, length: usize) -> i32;
        fn gn_random(buffer: *mut u8, length: usize) -> i32;
    }

    fn random(buffer: &mut [u8]) {
        // SAFETY: the host writes exactly this range.
        unsafe { gn_random(buffer.as_mut_ptr(), buffer.len()) };
    }

    struct Imports;

    // SAFETY, for all of them: the host only reads the range it is given,
    // which is live until the call returns, and does not call back.
    impl Host for Imports {
        fn fetch(&mut self, id: u32, request: Fetch) {
            let mut flags = 0;
            for (flag, set) in [
                (abi::FETCH_PROXIED, request.proxied),
                (abi::FETCH_UNCACHED, request.uncached),
                (abi::FETCH_BODY, request.body.is_some()),
            ] {
                flags |= if set { flag } else { 0 };
            }
            let mut record = Writer::default();
            record
                .bytes(request.method.as_bytes())
                .bytes(request.url.as_bytes())
                .number(request.headers.len() as u32);
            for header in &request.headers {
                record.bytes(header.name.as_bytes()).bytes(&header.value);
            }
            if let Some(body) = &request.body {
                record.bytes(body);
            }
            unsafe { gn_fetch(id, flags, record.0.as_ptr(), record.0.len()) };
        }

        fn read(&mut self, id: u32) {
            unsafe { gn_read(id) };
        }

        fn cancel(&mut self, id: u32) {
            unsafe { gn_cancel(id) };
        }

        fn changed(&mut self, connection: u32) {
            unsafe { gn_changed(connection) };
        }

        fn diagnostic(&mut self, message: &str) {
            unsafe { gn_diagnostic(message.as_ptr(), message.len()) };
        }
    }

    #[derive(Default)]
    struct State {
        gateway: Option<Gateway>,
        input: Vec<u8>,
        output: Vec<u8>,
    }

    struct Cell(UnsafeCell<State>);
    unsafe impl Sync for Cell {}
    static STATE: Cell =
        Cell(UnsafeCell::new(State { gateway: None, input: Vec::new(), output: Vec::new() }));

    /// Runs one call with the gateway, the bytes the host wrote and the bytes
    /// to hand out.
    fn call<Result>(run: impl FnOnce(&mut Gateway, &[u8], &mut Vec<u8>) -> Result) -> Result {
        // SAFETY: the module is single-threaded and no import calls it back,
        // so this is the only reference.
        let State { gateway, input, output } = unsafe { &mut *STATE.0.get() };
        run(gateway.get_or_insert_with(|| Gateway::new(random)), input, output)
    }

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

    fn count(result: Result<usize, Errno>) -> i32 {
        result.map_or_else(|error| -(error as i32), |count| count as i32)
    }

    fn headers(record: &mut Reader) -> Option<Vec<Header>> {
        (0..record.number()?)
            .map(|_| Some(Header { name: record.text()?, value: record.bytes()?.into() }))
            .collect()
    }

    fn configuration(
        record: &mut Reader,
    ) -> Option<(Option<Config>, BTreeMap<String, String>, usize)> {
        let limit = record.number()? as usize;
        let aliases = (0..record.number()?)
            .map(|_| Some((record.text()?, record.text()?)))
            .collect::<Option<_>>()?;
        if record.0.is_empty() {
            return Some((None, aliases, limit));
        }
        let proxy = Config {
            url: record.text()?,
            omits_from_anonymous_get: record.number()? != 0,
            range_alias: record.text().map(|alias| (!alias.is_empty()).then_some(alias))?,
            allowed: (0..record.number()?).map(|_| record.text()).collect::<Option<_>>()?,
        };
        Some((Some(proxy), aliases, limit))
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_input(length: usize) -> usize {
        // SAFETY: as in `call`.
        let input = unsafe { &mut (*STATE.0.get()).input };
        input.clear();
        input.shrink_to(1 << 20);
        if input.try_reserve(length).is_err() {
            return 0;
        }
        input.resize(length, 0);
        input.as_mut_ptr() as usize
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_output() -> usize {
        call(|_, _, output| output.as_ptr() as usize)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_configure(length: usize) -> i32 {
        call(|gateway, input, output| {
            let result = match configuration(&mut Reader(&input[..length])) {
                Some((proxy, aliases, limit)) => gateway.configure(proxy, aliases, limit),
                None => Err("the network gateway's configuration is cut short".into()),
            };
            *output = result.err().unwrap_or_default().into_bytes();
            output.len() as i32
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_certificate() -> i32 {
        call(|gateway, _, output| {
            *output = gateway.certificate().into_bytes();
            output.len() as i32
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_connect(connection: u32, port: u32, length: usize) -> i32 {
        call(|gateway, input, _| {
            let host = String::from_utf8_lossy(&input[..length]).into_owned();
            count(gateway.connect(connection, host, port as u16).map(|()| 0))
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_send(connection: u32, length: usize) -> i32 {
        call(|gateway, input, _| count(gateway.send(connection, &input[..length], &mut Imports)))
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_receive(connection: u32, room: usize, peek: u32) -> i32 {
        call(|gateway, _, output| {
            output.clear();
            count(
                gateway
                    .receive(connection, room, peek != 0, output, &mut Imports)
                    .map(|()| output.len()),
            )
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_readiness(connection: u32) -> i32 {
        call(|gateway, _, _| count(gateway.readiness(connection).map(|facts| facts as usize)))
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_close(connection: u32, reset: u32) -> i32 {
        call(|gateway, _, _| gateway.close(connection, reset != 0, &mut Imports));
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_response(id: u32, status: u32, has_body: u32, length: usize) -> i32 {
        call(|gateway, input, _| {
            let mut record = Reader(&input[..length]);
            let (Some(reason), Some(headers)) = (record.bytes(), headers(&mut record)) else {
                return -(Errno::EINVAL as i32);
            };
            gateway.response(id, status as u16, reason, headers, has_body != 0, &mut Imports);
            0
        })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_body(id: u32, length: usize) -> i32 {
        call(|gateway, input, _| gateway.body(id, &input[..length], &mut Imports));
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_end(id: u32) -> i32 {
        call(|gateway, _, _| gateway.end(id, &mut Imports));
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn gn_failed(id: u32, length: usize) -> i32 {
        call(|gateway, input, _| {
            gateway.failed(id, &String::from_utf8_lossy(&input[..length]), &mut Imports)
        });
        0
    }
}
