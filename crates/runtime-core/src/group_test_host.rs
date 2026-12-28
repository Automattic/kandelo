//! A host for unit tests that has a memory for one group.

use crate::process::{HostIO, test_host::NoopHost};
use alloc::{vec, vec::Vec};
use wasm_posix_shared::{Errno, WasmStat};

const PAGE: u64 = 65536;

// A native foreign-memory host: it models bytes and reports concrete
// effects, while the actual ProcessTable chooses every transition.
pub(crate) struct Host {
    bytes: Vec<u8>,
    resource: u64,
    maximum: u32,
    /// The page tables of the programs that ran here, by pid.
    programs: Vec<(u32, u32)>,
    /// The waits the kernel asked for: address and number.
    pub(crate) waits: Vec<(u32, u64)>,
}
pub(crate) fn storage_host() -> Host {
    Host {
        bytes: Vec::new(),
        resource: 0,
        maximum: 0,
        programs: Vec::new(),
        waits: Vec::new(),
    }
}
impl Host {
    /// Let the kernel reach the memory of process `pid`, whose page table is at
    /// `root`.
    pub(crate) fn runs(&mut self, pid: u32, root: u32) {
        self.programs.push((pid, root));
    }

    /// Where the bytes of process `pid` from `address` on are, page by page, if
    /// it may do to all of them what `right` stands for in a table entry.
    fn translate(&self, pid: i32, address: u64, length: usize, right: u32) -> Option<Vec<(usize, usize)>> {
        use wasm_posix_shared::program_extensions::memory_group_v3::ROOT_HEADER_BYTES;
        let &(_, root) = self.programs.iter().rev().find(|(program, _)| *program == pid as u32)?;
        let (mut at, end, mut parts) = (address, address + length as u64, Vec::new());
        while at < end {
            let entry = root as usize + ROOT_HEADER_BYTES as usize + (at / PAGE) as usize * 4;
            let entry = u32::from_le_bytes(self.bytes.get(entry..entry + 4)?.try_into().unwrap());
            if at >= u64::from(u32::MAX) || entry & right == 0 {
                return None;
            }
            let part = (PAGE - at % PAGE).min(end - at);
            parts.push(((entry & 0xffff_0000) as usize + (at % PAGE) as usize, part as usize));
            at += part;
        }
        Some(parts)
    }
}
// Native tests run in parallel threads; each counts its own kicks.
std::thread_local! {
    static KGPU_KICKS: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}
/// Take the number of `kgpu_kick` calls this thread's storage hosts saw.
pub(crate) fn take_kgpu_kicks() -> u32 {
    KGPU_KICKS.with(|kicks| kicks.replace(0))
}
macro_rules! noop {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {$ (
        fn $name(&mut self, $($arg: $ty),*) -> $ret { NoopHost.$name($($arg),*) }
    )*};
}
impl HostIO for Host {
    noop! {
        fn host_close(h: i64) -> Result<(), Errno>;
        fn host_read(h: i64, b: &mut [u8]) -> Result<usize, Errno>;
        fn host_write(h: i64, b: &[u8]) -> Result<usize, Errno>;
        fn host_fstat(h: i64) -> Result<WasmStat, Errno>;
        fn host_readdir(h: i64, b: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno>;
        fn host_clock_gettime(c: u32) -> Result<(i64, i64), Errno>;
        fn host_ftruncate(h: i64, l: i64) -> Result<(), Errno>;
        fn host_fsync(h: i64) -> Result<(), Errno>;
        fn host_fchmod(h: i64, m: u32) -> Result<bool, Errno>;
        fn host_getrandom(b: &mut [u8]) -> Result<usize, Errno>;
        fn host_net_connect(h: i32, a: &[u8], p: u16, peer: crate::socket::PeerCred) -> Result<(), Errno>;
        fn host_net_connect_status(h: i32) -> Result<(), Errno>;
        fn host_net_send(h: i32, d: &[u8]) -> Result<usize, Errno>;
        fn host_net_close(h: i32, r: bool) -> Result<(), Errno>;
        fn host_net_recv(h: i32, b: &mut [u8]) -> Result<usize, Errno>;
        fn host_getaddrinfo(n: &[u8], r: &mut [u8]) -> Result<usize, Errno>;
        fn bind_framebuffer(p: i32, a: usize, l: usize, w: u32, h: u32, s: u32, f: u32) -> ();
        fn unbind_framebuffer(p: i32) -> ();
        fn fb_write(p: i32, o: usize, b: &[u8]) -> ();
    }
    fn kgpu_kick(&self) {
        KGPU_KICKS.with(|kicks| kicks.set(kicks.get() + 1));
    }
    fn proc_validate_range(
        &mut self, pid: i32, address: u64, length: usize, access: wasm_posix_shared::ProcessMemoryAccess,
    ) -> i32 {
        let right = if access == wasm_posix_shared::ProcessMemoryAccess::Write { 2 } else { 1 };
        if self.translate(pid, address, length, right).is_some() { 0 } else { -(Errno::EFAULT as i32) }
    }
    fn proc_read_bytes(&mut self, pid: i32, address: u64, output: &mut [u8]) -> i32 {
        let Some(parts) = self.translate(pid, address, output.len(), 1) else { return -(Errno::EFAULT as i32) };
        let mut done = 0;
        for (at, length) in parts {
            output[done..done + length].copy_from_slice(&self.bytes[at..at + length]);
            done += length;
        }
        0
    }
    fn proc_write_bytes(&mut self, pid: i32, address: u64, input: &[u8]) -> i32 {
        let Some(parts) = self.translate(pid, address, input.len(), 2) else { return -(Errno::EFAULT as i32) };
        let mut done = 0;
        for (at, length) in parts {
            self.bytes[at..at + length].copy_from_slice(&input[done..done + length]);
            done += length;
        }
        0
    }
    fn group_memory_create(
        &mut self,
        resource: u64,
        initial: u32,
        maximum: u32,
    ) -> Result<(), Errno> {
        assert!(self.bytes.is_empty());
        self.resource = resource;
        self.maximum = maximum;
        self.bytes = vec![0; initial as usize * PAGE as usize];
        Ok(())
    }
    fn group_memory_drop(&mut self, resource: u64) -> Result<(), Errno> {
        assert_eq!(resource, self.resource);
        self.bytes = Vec::new();
        Ok(())
    }
    fn group_memory_pages(&self, resource: u64) -> Result<u32, Errno> {
        assert_eq!(resource, self.resource);
        Ok((self.bytes.len() / PAGE as usize) as u32)
    }
    fn group_memory_grow(&mut self, resource: u64, pages: u32) -> Result<u32, Errno> {
        let old = self.group_memory_pages(resource)?;
        if pages > self.maximum - old {
            return Err(Errno::ENOMEM);
        }
        self.bytes.resize((old + pages) as usize * PAGE as usize, 0);
        Ok(old)
    }
    fn group_memory_read(
        &self,
        resource: u64,
        address: u32,
        output: &mut [u8],
    ) -> Result<(), Errno> {
        assert_eq!(resource, self.resource);
        let bytes = self
            .bytes
            .get(address as usize..address as usize + output.len())
            .ok_or(Errno::EFAULT)?;
        output.copy_from_slice(bytes);
        Ok(())
    }
    fn group_memory_write(
        &mut self,
        resource: u64,
        address: u32,
        input: &[u8],
    ) -> Result<(), Errno> {
        assert_eq!(resource, self.resource);
        let bytes = self
            .bytes
            .get_mut(address as usize..address as usize + input.len())
            .ok_or(Errno::EFAULT)?;
        bytes.copy_from_slice(input);
        Ok(())
    }
    fn group_memory_fill(
        &mut self,
        resource: u64,
        address: u32,
        length: u32,
        byte: u8,
    ) -> Result<(), Errno> {
        assert_eq!(resource, self.resource);
        self.bytes
            .get_mut(address as usize..address as usize + length as usize)
            .ok_or(Errno::EFAULT)?
            .fill(byte);
        Ok(())
    }
    fn group_memory_copy(
        &mut self,
        resource: u64,
        destination: u32,
        source: u32,
        length: u32,
    ) -> Result<(), Errno> {
        assert_eq!(resource, self.resource);
        self.bytes.copy_within(
            source as usize..(u64::from(source) + u64::from(length)) as usize,
            destination as usize,
        );
        Ok(())
    }
    fn group_memory_atomic_load(&self, resource: u64, address: u32) -> Result<u32, Errno> {
        let mut bytes = [0; 4];
        self.group_memory_read(resource, address, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }
    fn group_memory_atomic_store(
        &mut self,
        resource: u64,
        address: u32,
        value: u32,
    ) -> Result<(), Errno> {
        self.group_memory_write(resource, address, &value.to_le_bytes())
    }
    fn group_memory_atomic_compare_exchange(
        &mut self,
        resource: u64,
        address: u32,
        expected: u32,
        value: u32,
    ) -> Result<u32, Errno> {
        let old = self.group_memory_atomic_load(resource, address)?;
        if old == expected {
            self.group_memory_atomic_store(resource, address, value)?;
        }
        Ok(old)
    }
    fn group_memory_atomic_notify(
        &mut self,
        resource: u64,
        _address: u32,
        _count: u32,
    ) -> Result<u32, Errno> {
        assert_eq!(resource, self.resource);
        Ok(0)
    }
    fn group_memory_wait(
        &mut self, resource: u64, address: u32, expected: u32, _ms: u32, token: u64,
    ) -> Result<bool, Errno> {
        let waits = self.group_memory_atomic_load(resource, address)? == expected;
        if waits {
            self.waits.push((address, token));
        }
        Ok(waits)
    }
}
