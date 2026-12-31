//! A `poll`, `ppoll`, `select` or `pselect6` request, read from the program
//! that makes it.
//!
//! These calls pass structures that a fixed description cannot size: an array
//! of descriptors, sets as long as the highest one, a time and a signal mask.
//! [`Readiness::read`] copies them when the call starts. A call that waits
//! runs again on that copy, so another thread cannot change the request
//! meanwhile. The dispatcher overwrites its input with the answer; each
//! attempt starts from the original.

use wasm_posix_shared::abi::extended_syscalls::{SYS_PPOLL, SYS_PSELECT6};
use wasm_posix_shared::kernel_scratch_wire::SIGNAL_MASK_BYTES;
use wasm_posix_shared::platform_limits::MAX_REPORTABLE_TRANSFER_BYTES;
use wasm_posix_shared::{Errno, Syscall, WasmPollFd};

use crate::IoBuffer;
use crate::channel_scratch::ChannelScratchRegion;
use crate::guest_ptr::{access, check_writable};
use crate::guest_request::{address, scalar_arguments};
use crate::process::HostIO;

const POLL_FD_BYTES: usize = size_of::<WasmPollFd>();

/// Memory of the program, and where its copy starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span {
    address: u64,
    offset: usize,
    size: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Readiness {
    args: [i64; 6],
    /// Words, because the dispatcher reads the copies as the structures they
    /// are.
    data: IoBuffer<u64>,
    /// What the answer replaces: the array, or the sets.
    outputs: [Span; 3],
    /// Where the original sets start, each as far from the last as its copy.
    originals: usize,
    /// How long the call may wait. `None` is for ever.
    pub timeout_ns: Option<u64>,
}

/// Whether `nr` waits for descriptors to become ready, and is read here.
pub fn awaits_readiness(nr: u32) -> bool {
    selects(nr) || nr == Syscall::Poll as u32 || nr == SYS_PPOLL
}

fn selects(nr: u32) -> bool {
    nr == Syscall::Select as u32 || nr == SYS_PSELECT6
}

struct Guest<'a> {
    host: &'a mut dyn HostIO,
    pid: u32,
    pointer_width: u8,
}

impl Guest<'_> {
    fn read(&mut self, at: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        if at == 0 || self.host.proc_read_bytes(self.pid as i32, at, bytes) < 0 { Err(Errno::EFAULT) } else { Ok(()) }
    }

    /// Two numbers of `width` bytes each.
    fn pair(&mut self, at: u64, width: usize) -> Result<[i64; 2], Errno> {
        let mut bytes = [0; 16];
        self.read(at, &mut bytes[..2 * width])?;
        let number = |bytes: &[u8]| match width {
            4 => i64::from(i32::from_le_bytes(bytes.try_into().unwrap())),
            _ => i64::from_le_bytes(bytes.try_into().unwrap()),
        };
        Ok([number(&bytes[..width]), number(&bytes[width..2 * width])])
    }

    /// The time at `at`, whose second number counts units of `unit_ns`.
    fn time(&mut self, at: i64, width: usize, unit_ns: u64) -> Result<Option<u64>, Errno> {
        if at == 0 {
            return Ok(None);
        }
        let [seconds, part] = self.pair(address(at, self.pointer_width)?, width)?;
        let (Ok(seconds), Ok(part)) = (u64::try_from(seconds), u64::try_from(part)) else { return Err(Errno::EINVAL) };
        if part >= 1_000_000_000 / unit_ns {
            return Err(Errno::EINVAL);
        }
        Ok(Some(seconds.saturating_mul(1_000_000_000).saturating_add(part * unit_ns)))
    }

    fn mask(&mut self, at: u64, size: u64) -> Result<[u8; 8], Errno> {
        if size != u64::from(SIGNAL_MASK_BYTES) {
            return Err(Errno::EINVAL);
        }
        let mut mask = [0; 8];
        self.read(at, &mut mask)?;
        Ok(mask)
    }

    /// Copy `size` bytes at `at`, which the answer will replace.
    fn input(&mut self, at: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        self.read(at, bytes)?;
        check_writable(self.host, self.pid as i32, at, bytes.len())
    }
}

impl Readiness {
    pub fn read(
        host: &mut dyn HostIO,
        pid: u32,
        pointer_width: u8,
        nr: u32,
        raw: &[i64; 6],
    ) -> Result<Self, Errno> {
        let mut guest = Guest { host, pid, pointer_width };
        if selects(nr) { Self::read_select(&mut guest, nr, raw) } else { Self::read_poll(&mut guest, nr, raw) }
    }

    fn new(bytes: usize) -> Result<Self, Errno> {
        // Even an empty copy has an address.
        let words = bytes.div_ceil(8).max(1);
        let mut data = IoBuffer::new();
        data.try_reserve(words)?;
        data.resize(words, 0);
        Ok(Self { args: [0; 6], data, outputs: [Span::default(); 3], originals: 0, timeout_ns: None })
    }

    fn read_poll(guest: &mut Guest, nr: u32, raw: &[i64; 6]) -> Result<Self, Errno> {
        // The other arguments are addresses.
        let count = scalar_arguments(nr, &[0, raw[1], 0, 0, 0, 0], guest.pointer_width)?[1] as usize;
        let size = count.checked_mul(POLL_FD_BYTES).filter(|size| *size <= MAX_REPORTABLE_TRANSFER_BYTES);
        let size = size.ok_or(Errno::EINVAL)?;
        let mut request = Self::new(size)?;
        if size != 0 {
            let at = address(raw[0], guest.pointer_width)?;
            guest.input(at, &mut request.bytes_mut()[..size])?;
            request.outputs[0] = Span { address: at, offset: 0, size };
        }
        request.args[0] = request.start() as i64;
        request.args[1] = count as i64;
        if nr != SYS_PPOLL {
            request.timeout_ns = u64::try_from(raw[2] as i32).ok().map(|ms| ms * 1_000_000);
            return Ok(request);
        }
        request.timeout_ns = guest.time(raw[2], 8, 1)?;
        if raw[3] != 0 {
            let mask = guest.mask(address(raw[3], guest.pointer_width)?, address(raw[4], guest.pointer_width)?)?;
            let half = |at: usize| i64::from(u32::from_le_bytes(mask[at..at + 4].try_into().unwrap()));
            request.args[3..].copy_from_slice(&[1, half(0), half(4)]);
        }
        Ok(request)
    }

    fn read_select(guest: &mut Guest, nr: u32, raw: &[i64; 6]) -> Result<Self, Errno> {
        let count = i64::from(raw[0] as i32);
        let slot = wasm_posix_shared::select::slot_bytes(count)?;
        // A program's `fd_set` is an array of its `long`s.
        let word = usize::from(guest.pointer_width);
        let size = (count as usize).div_ceil(8 * word) * word;
        // The sets, the mask where the dispatcher expects it, the originals.
        let mask_offset = 3 * slot;
        let originals = mask_offset + SIGNAL_MASK_BYTES as usize;
        let mut request = Self::new(originals + 3 * slot)?;
        request.args[0] = count;
        request.originals = originals;
        for index in 0..3 {
            if raw[index + 1] == 0 || size == 0 {
                continue;
            }
            let at = address(raw[index + 1], guest.pointer_width)?;
            let from = originals + index * slot;
            guest.input(at, &mut request.bytes_mut()[from..from + size])?;
            request.outputs[index] = Span { address: at, offset: index * slot, size };
            request.args[index + 1] = (request.start() + index * slot) as i64;
        }
        if nr != SYS_PSELECT6 {
            request.timeout_ns = guest.time(raw[4], word, 1_000)?;
            return Ok(request);
        }
        request.timeout_ns = guest.time(raw[4], 8, 1)?;
        if raw[5] != 0 {
            let [at, length] = guest.pair(address(raw[5], guest.pointer_width)?, word)?;
            let (at, length) = (address(at, guest.pointer_width)?, address(length, guest.pointer_width)?);
            if at != 0 {
                let mask = guest.mask(at, length)?;
                request.bytes_mut()[mask_offset..originals].copy_from_slice(&mask);
                request.args[5] = (request.start() + mask_offset) as i64;
            }
        }
        Ok(request)
    }

    /// The arguments for the next attempt, the `last` one if the time is up.
    pub fn attempt(&mut self, nr: u32, last: bool) -> &[i64; 6] {
        // The dispatcher only tells whether a call may wait.
        let timeout = match self.timeout_ns {
            _ if last => 0,
            None => -1,
            Some(ns) => i64::from(ns != 0),
        };
        if selects(nr) {
            let (sets, originals) = (self.outputs, self.originals);
            for set in sets {
                self.bytes_mut().copy_within(originals + set.offset..originals + set.offset + set.size, set.offset);
            }
            self.args[4] = timeout;
        } else {
            self.args[2] = timeout;
        }
        &self.args
    }

    /// The memory its address arguments may name.
    pub fn region(&self) -> Result<ChannelScratchRegion, Errno> {
        ChannelScratchRegion::new(self.start(), self.data.len() * 8)
    }

    /// Fail as [`Self::write_results`] would, now that the call waited.
    pub fn check_results(&self, host: &mut dyn HostIO, pid: u32) -> Result<(), Errno> {
        self.outputs.iter().try_for_each(|output| check_writable(host, pid as i32, output.address, output.size))
    }

    /// Tell the program what is ready.
    pub fn write_results(&self, host: &mut dyn HostIO, pid: u32) -> Result<(), Errno> {
        for output in self.outputs.iter().filter(|output| output.size != 0) {
            let bytes = &self.bytes()[output.offset..output.offset + output.size];
            access(host.proc_write_bytes(pid as i32, output.address, bytes))?;
        }
        Ok(())
    }

    /// Every descriptor that `nr` asks about.
    pub fn descriptors(&self, nr: u32) -> impl Iterator<Item = i32> + '_ {
        let (array, sets) = if selects(nr) { (Span::default(), self.outputs) } else { (self.outputs[0], Default::default()) };
        let bytes = self.bytes();
        let listed = bytes[array.offset..array.offset + array.size]
            .chunks_exact(POLL_FD_BYTES)
            .map(|entry| i32::from_le_bytes(entry[..4].try_into().unwrap()));
        let set_bytes = sets.iter().map(|set| set.size).max().unwrap_or(0);
        let chosen = (0..(set_bytes * 8).min(self.args[0].max(0) as usize)).filter(move |fd| {
            sets.iter().any(|set| {
                set.size != 0 && bytes[self.originals + set.offset + fd / 8] & (1 << (fd % 8)) != 0
            })
        });
        listed.chain(chosen.map(|fd| fd as i32)).filter(|fd| *fd >= 0)
    }

    fn start(&self) -> usize {
        self.data.as_ptr() as usize
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: any word is eight bytes.
        unsafe { core::slice::from_raw_parts(self.data.as_ptr().cast(), self.data.len() * 8) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: any word is eight bytes, and any eight bytes are a word.
        unsafe { core::slice::from_raw_parts_mut(self.data.as_mut_ptr().cast(), self.data.len() * 8) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::GuestMemoryHost;
    use alloc::vec::Vec;

    const A: i64 = 0x100;
    const B: i64 = 0x200;
    const C: i64 = 0x300;
    const D: i64 = 0x400;

    fn host(contents: &[(i64, &[u8])]) -> GuestMemoryHost {
        let mut host = GuestMemoryHost::new(0, 0x1000);
        for (at, bytes) in contents {
            assert!(host.proc_write_bytes(1, *at as u64, bytes) >= 0);
        }
        host
    }

    fn time(seconds: i64, part: i64) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&seconds.to_le_bytes());
        bytes[8..].copy_from_slice(&part.to_le_bytes());
        bytes
    }

    fn read(host: &mut GuestMemoryHost, width: u8, nr: u32, raw: [i64; 6]) -> Result<Readiness, Errno> {
        Readiness::read(host, 1, width, nr, &raw)
    }

    #[test]
    fn a_poll_keeps_its_array_and_its_time() {
        let fds = [5, 0, 0, 0, 1, 0, 0, 0, 255, 255, 255, 255, 1, 0, 0, 0];
        let mut host = host(&[(A, &fds), (B, &time(1, 500)), (C, &[1, 0, 0, 0, 2, 0, 0, 0])]);
        let poll = Syscall::Poll as u32;
        let mut request = read(&mut host, 4, poll, [A, 2, 7, 0, 0, 0]).unwrap();
        assert_eq!(request.timeout_ns, Some(7_000_000));
        assert_eq!(request.descriptors(poll).collect::<Vec<_>>(), [5], "a negative one is none");
        assert_eq!(request.attempt(poll, false)[1..3], [2, 1]);
        assert_eq!(request.attempt(poll, true)[2], 0, "the last look does not wait");
        assert_eq!(read(&mut host, 4, poll, [A, 2, -1, 0, 0, 0]).unwrap().timeout_ns, None);
        assert_eq!(read(&mut host, 4, poll, [0, 0, 0, 0, 0, 0]).unwrap().descriptors(poll).count(), 0);
        assert_eq!(read(&mut host, 4, poll, [0, 1, 0, 0, 0, 0]), Err(Errno::EFAULT));

        let masked = read(&mut host, 4, SYS_PPOLL, [A, 2, B, C, 8, 0]).unwrap();
        assert_eq!((masked.timeout_ns, &masked.args[3..]), (Some(1_000_000_500), &[1, 1, 2][..]));
        assert_eq!(read(&mut host, 4, SYS_PPOLL, [A, 2, 0, C, 4, 0]), Err(Errno::EINVAL));
        assert!(host.proc_write_bytes(1, B as u64, &time(0, 1_000_000_000)) >= 0);
        assert_eq!(read(&mut host, 4, SYS_PPOLL, [A, 2, B, 0, 0, 0]), Err(Errno::EINVAL));
    }

    #[test]
    fn each_attempt_of_a_select_starts_from_the_programs_sets() {
        let select = Syscall::Select as u32;
        // 32-bit `struct timeval`.
        let mut host = host(&[(A, &[0b1000, 0, 0, 0]), (B, &[0, 0b10, 0, 0]), (C, &[2, 0, 0, 0, 5, 0, 0, 0])]);
        let mut request = read(&mut host, 4, select, [10, A, 0, B, C, 0]).unwrap();
        assert_eq!(request.timeout_ns, Some(2_000_005_000));
        assert_eq!(request.descriptors(select).collect::<Vec<_>>(), [3, 9]);
        let slot = wasm_posix_shared::select::slot_bytes(10).unwrap();
        let start = request.start() as i64;
        assert_eq!(request.attempt(select, false)[..5], [10, start, 0, start + 2 * slot as i64, 1]);
        request.bytes_mut()[0] = 0;
        request.attempt(select, false);
        assert_eq!(request.bytes()[0], 0b1000);
        request.bytes_mut()[2 * slot + 1] = 0;
        // While the call waited, the page became shared and memory ran out.
        host.no_memory = true;
        assert_eq!(request.check_results(&mut host, 1), Err(Errno::ENOMEM));
        host.no_memory = false;
        request.check_results(&mut host, 1).unwrap();
        request.write_results(&mut host, 1).unwrap();
        let mut set = [0; 4];
        assert!(host.proc_read_bytes(1, B as u64, &mut set) >= 0);
        assert_eq!(set, [0; 4]);
        assert_eq!(read(&mut host, 4, select, [-1, 0, 0, 0, 0, 0]), Err(Errno::EINVAL));
    }

    #[test]
    fn a_pselect_reads_the_mask_through_its_descriptor() {
        let mut descriptor = [0; 16];
        descriptor[..8].copy_from_slice(&(D as u64).to_le_bytes());
        descriptor[8] = 8;
        let mut host = host(&[(A, &[1; 8]), (B, &time(0, 3)), (C, &descriptor), (D, &[9; 8])]);
        let request = read(&mut host, 8, SYS_PSELECT6, [64, A, 0, 0, B, C]).unwrap();
        let mask = request.args[5] as usize - request.start();
        assert_eq!((request.timeout_ns, &request.bytes()[mask..mask + 8]), (Some(3), &[9; 8][..]));
        assert_eq!(request.descriptors(SYS_PSELECT6).count(), 8);
    }
}
