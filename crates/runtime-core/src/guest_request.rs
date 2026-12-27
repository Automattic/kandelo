//! One system call's arguments, read from the program that makes it.
//!
//! A program passes numbers and addresses in its own memory. The dispatcher
//! wants kernel memory behind every address that
//! `wasm_posix_shared::host_abi` describes. [`GuestRequest::read`] makes that
//! copy once, when the call starts, so another thread cannot change the
//! request while it runs or waits: a blocked call keeps its `GuestRequest`
//! and runs again on it. [`GuestRequest::write_results`] copies what the call
//! produced back when it ends.
//!
//! An argument the kernel follows itself
//! ([`SyscallArgSize::KernelDereferenced`]) stays the program's address.

use wasm_posix_shared::abi::extended_syscalls::SYS_ACCEPT4;
use wasm_posix_shared::channel_scalar::{self, ChannelScalarKind};
use wasm_posix_shared::host_abi::{SyscallArgDesc, SyscallArgDirection, SyscallArgSize};
use wasm_posix_shared::kernel_scratch_wire::SOCKADDR_STORAGE_BYTES;
use wasm_posix_shared::platform_limits::MAX_REPORTABLE_TRANSFER_BYTES;
use wasm_posix_shared::{Errno, ProcessMemoryAccess, Syscall};

use crate::IoBuffer;
use crate::channel_scratch::ChannelScratchRegion;
use crate::process::HostIO;

/// No system call has more address arguments than this.
const MAX_COPIES: usize = 3;

/// An address argument and the kernel's copy of what it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copied {
    desc: &'static SyscallArgDesc,
    address: u64,
    /// Where the copy starts, in bytes.
    offset: usize,
    size: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GuestRequest {
    pub nr: u32,
    args: [i64; 6],
    /// Words, because a handler may read any copy as the structure it is.
    data: IoBuffer<u64>,
    copies: [Option<Copied>; MAX_COPIES],
}

/// The value of an unsigned argument as a program of `pointer_width` passes
/// it: a wasm32 one may arrive with its top bit extended.
fn unsigned(raw: i64, pointer_width: u8) -> Option<u64> {
    if pointer_width != 4 {
        return Some(raw as u64);
    }
    (raw == i64::from(raw as i32) || raw as u64 == u64::from(raw as u32)).then_some(u64::from(raw as u32))
}

pub(crate) fn address(raw: i64, pointer_width: u8) -> Result<u64, Errno> {
    unsigned(raw, pointer_width).ok_or(Errno::EFAULT)
}

/// Read every number as `channel_scalar` says the call takes it.
pub fn scalar_arguments(nr: u32, raw: &[i64; 6], pointer_width: u8) -> Result<[i64; 6], Errno> {
    let mut args = *raw;
    for (index, arg) in args.iter_mut().enumerate() {
        *arg = match channel_scalar::argument_kind(nr, index) {
            ChannelScalarKind::I32 | ChannelScalarKind::SplitI64HighI32 => i64::from(*arg as i32),
            ChannelScalarKind::U32 | ChannelScalarKind::SplitI64LowU32 => i64::from(*arg as u32),
            ChannelScalarKind::ExactU32 => i64::from(u32::try_from(*arg as u64).map_err(|_| Errno::EINVAL)?),
            ChannelScalarKind::ProcessSize => unsigned(*arg, pointer_width).ok_or(Errno::EINVAL)? as i64,
            ChannelScalarKind::ProcessAddress => address(*arg, pointer_width)? as i64,
            ChannelScalarKind::I64 => *arg,
        };
    }
    Ok(args)
}

/// The most bytes a result of this argument can have, for one whose room the
/// program gives in memory of its own.
fn largest_result(nr: u32, index: usize) -> Option<usize> {
    let names_a_socket = match Syscall::from_u32(nr) {
        Some(Syscall::Recvfrom) => index == 4,
        Some(Syscall::Accept) => index == 1,
        _ => nr == SYS_ACCEPT4 && index == 1,
    };
    names_a_socket.then_some(SOCKADDR_STORAGE_BYTES as usize)
}

/// Refuse an argument larger than the call could use, before it is copied.
fn check_size(nr: u32, index: usize, size: usize) -> Result<(), Errno> {
    let limit = match (Syscall::from_u32(nr), index) {
        (Some(Syscall::Sendto), 4) | (Some(Syscall::Connect), 1) => SOCKADDR_STORAGE_BYTES as usize,
        _ => MAX_REPORTABLE_TRANSFER_BYTES,
    };
    if size > limit { Err(Errno::EINVAL) } else { Ok(()) }
}

impl GuestRequest {
    pub fn read(
        host: &mut dyn HostIO,
        pid: u32,
        pointer_width: u8,
        nr: u32,
        raw: &[i64; 6],
    ) -> Result<Self, Errno> {
        let pid = pid as i32;
        let mut raw = *raw;
        let mut request = Self {
            nr,
            args: scalar_arguments(nr, &raw, pointer_width)?,
            data: IoBuffer::new(),
            copies: [None; MAX_COPIES],
        };
        let descriptor = wasm_posix_shared::host_abi::request_arg_descriptor(nr);
        let descs = descriptor.map_or(&[][..], |descriptor| descriptor.args);
        // Read once, whatever the order of the descriptions: the room for a
        // result and the word that says how much there is must agree.
        let mut lengths = [None; 6];
        for desc in descs {
            let SyscallArgSize::Deref { arg_index } = desc.size else { continue };
            let (index, length_index) = (desc.arg_index as usize, arg_index as usize);
            if raw[index] == 0 {
                // Its length is ignored with it.
                raw[length_index] = 0;
                continue;
            }
            let at = address(raw[length_index], pointer_width)?;
            let mut word = [0; 4];
            if at == 0 || host.proc_read_bytes(pid, at, &mut word) < 0 {
                return Err(Errno::EFAULT);
            }
            let limit = largest_result(nr, index).ok_or(Errno::EINVAL)?;
            lengths[length_index] = Some((u32::from_le_bytes(word) as usize).min(limit) as u32);
        }
        let mut copied = 0;
        for desc in descs {
            let index = desc.arg_index as usize;
            let length = match desc.size {
                SyscallArgSize::KernelDereferenced => continue,
                SyscallArgSize::Arg { arg_index, multiplier, add } => {
                    let count = usize::try_from(request.args[arg_index as usize]).map_err(|_| Errno::EINVAL)?;
                    count
                        .checked_mul(multiplier as usize)
                        .and_then(|length| length.checked_add(add as usize))
                        .ok_or(Errno::EINVAL)?
                }
                SyscallArgSize::Deref { arg_index } => lengths[arg_index as usize].unwrap_or(0) as usize,
                SyscallArgSize::Fixed { size } => size as usize,
                SyscallArgSize::ProcessLayout { wasm32_size, wasm64_size } => {
                    if pointer_width == 4 { wasm32_size as usize } else { wasm64_size as usize }
                }
                SyscallArgSize::CString { .. } => return Err(Errno::ENOSYS),
            };
            // An empty buffer's address is not looked at.
            let ignored = length == 0 && matches!(desc.size, SyscallArgSize::Arg { .. });
            let at = if ignored { 0 } else { address(raw[index], pointer_width)? };
            if at == 0 && !ignored {
                if desc.required {
                    return Err(Errno::EFAULT);
                }
                request.args[index] = 0;
                continue;
            }
            check_size(nr, index, length)?;
            if length != 0
                && desc.direction != SyscallArgDirection::In
                && host.proc_validate_range(pid, at, length, ProcessMemoryAccess::Write) < 0
            {
                return Err(Errno::EFAULT);
            }
            let words = request.data.len();
            let offset = words * 8;
            request.data.try_reserve(length.div_ceil(8))?;
            request.data.resize(words + length.div_ceil(8), 0);
            let bytes = &mut request.bytes_mut()[offset..offset + length];
            if desc.direction != SyscallArgDirection::Out {
                match lengths[index] {
                    Some(length) => bytes.copy_from_slice(&length.to_le_bytes()),
                    None if host.proc_read_bytes(pid, at, bytes) < 0 => return Err(Errno::EFAULT),
                    None => {}
                }
            }
            request.copies[copied] = Some(Copied { desc, address: at, offset, size: length });
            copied += 1;
        }
        // The copies do not move any more.
        let start = request.data.as_ptr() as usize;
        for copy in request.copies.iter().flatten() {
            // The dispatcher takes an empty one to be at the start.
            let offset = if copy.size == 0 { 0 } else { copy.offset };
            request.args[copy.desc.arg_index as usize] = (start + offset) as i64;
        }
        Ok(request)
    }

    /// The arguments as the dispatcher takes them.
    pub fn args(&self) -> &[i64; 6] {
        &self.args
    }

    /// The memory its address arguments may name.
    pub fn region(&self) -> Result<ChannelScratchRegion, Errno> {
        ChannelScratchRegion::new(self.data.as_ptr() as usize, self.data.len() * 8)
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: any word is eight bytes.
        unsafe { core::slice::from_raw_parts(self.data.as_ptr().cast(), self.data.len() * 8) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: any word is eight bytes, and any eight bytes are a word.
        unsafe { core::slice::from_raw_parts_mut(self.data.as_mut_ptr().cast(), self.data.len() * 8) }
    }

    /// Copy the results of the call to the program. `result` is what it
    /// returned, or `None` if it failed.
    pub fn write_results(&self, host: &mut dyn HostIO, pid: u32, result: Option<i64>) -> Result<(), Errno> {
        for copy in self.copies.iter().flatten() {
            let size = match (copy.desc.direction, copy.desc.size, result) {
                (SyscallArgDirection::In, ..) | (.., None) => continue,
                (SyscallArgDirection::InOut, ..) => copy.size,
                // A datagram may be longer than the room for it.
                (SyscallArgDirection::Out, SyscallArgSize::Arg { .. }, Some(result)) => {
                    copy.size.min(usize::try_from(result).unwrap_or(0))
                }
                (SyscallArgDirection::Out, SyscallArgSize::Deref { arg_index }, _) => {
                    copy.size.min(self.word_of(arg_index)? as usize)
                }
                (SyscallArgDirection::Out, ..) => copy.size,
            };
            let bytes = &self.bytes()[copy.offset..copy.offset + size];
            if size != 0 && host.proc_write_bytes(pid as i32, copy.address, bytes) < 0 {
                return Err(Errno::EFAULT);
            }
        }
        Ok(())
    }

    /// The kernel's copy of what argument `index` names, if it names something.
    pub fn argument(&self, index: u8) -> Option<&[u8]> {
        let copy = self.copies.iter().flatten().find(|copy| copy.desc.arg_index == index)?;
        self.bytes().get(copy.offset..copy.offset + copy.size)
    }

    fn word_of(&self, index: u8) -> Result<u32, Errno> {
        let word = self.argument(index).and_then(|bytes| bytes.get(..4)).ok_or(Errno::EIO)?;
        Ok(u32::from_le_bytes(word.try_into().map_err(|_| Errno::EIO)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::GuestMemoryHost;

    const DATA: u64 = 0x1000;
    const NAME: u64 = 0x2000;
    const LENGTH: u64 = 0x2100;

    fn read(host: &mut GuestMemoryHost, nr: Syscall, raw: [i64; 6]) -> Result<GuestRequest, Errno> {
        GuestRequest::read(host, 1, 4, nr as u32, &raw)
    }

    /// The bytes the dispatcher finds at argument `index`.
    fn at(request: &GuestRequest, index: usize, length: usize) -> &[u8] {
        let offset = request.args()[index] as usize - request.region().unwrap().start();
        &request.bytes()[offset..offset + length]
    }

    #[test]
    fn a_request_holds_what_the_program_passed_when_it_made_the_call() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        host.poke(DATA, b"payload");
        host.poke(NAME, &[2, 0, 1]);
        let request =
            read(&mut host, Syscall::Sendto, [3, DATA as i64, 7, 64, NAME as i64, 3]).unwrap();
        host.poke(DATA, b"changed");
        host.poke(NAME, &[9, 9, 9]);
        assert_eq!((at(&request, 1, 7), at(&request, 4, 3)), (&b"payload"[..], &[2, 0, 1][..]));
        assert_eq!((request.args()[0], request.args()[2], request.args()[3]), (3, 7, 64));
        // The dispatcher checks the same layout.
        assert_eq!(request.args()[1] as usize, request.region().unwrap().start());
        assert_eq!(request.args()[4], request.args()[1] + 8);
        request.write_results(&mut host, 1, Some(7)).unwrap();
        assert_eq!(host.peek(DATA, 7), b"changed", "nothing of it is a result");
    }

    #[test]
    fn a_result_goes_back_as_far_as_there_is_room() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        host.poke(DATA, &[0xaa; 8]);
        host.poke(NAME, &[0xaa; 8]);
        host.poke(LENGTH, &4u32.to_le_bytes());
        let raw = [3, DATA as i64, 8, 0, NAME as i64, LENGTH as i64];
        let mut request = read(&mut host, Syscall::Recvfrom, raw).unwrap();
        let start = request.region().unwrap().start();
        let [data, name, length] = [1, 4, 5].map(|index| request.args()[index] as usize - start);
        request.bytes_mut()[data..data + 8].copy_from_slice(b"answered");
        request.bytes_mut()[name..name + 4].copy_from_slice(b"name");
        request.bytes_mut()[length..length + 4].copy_from_slice(&16u32.to_le_bytes());
        request.write_results(&mut host, 1, Some(3)).unwrap();
        assert_eq!(host.peek(DATA, 8), b"ans\xaa\xaa\xaa\xaa\xaa");
        assert_eq!(host.peek(NAME, 8), b"name\xaa\xaa\xaa\xaa");
        assert_eq!(host.peek(LENGTH, 4), 16u32.to_le_bytes(), "the length it would have had");

        host.poke(DATA, &[0xaa; 8]);
        request.write_results(&mut host, 1, None).unwrap();
        assert_eq!(host.peek(DATA, 8), [0xaa; 8], "a failed call has no result");
    }

    #[test]
    fn an_argument_that_names_nothing_is_refused_or_ignored() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        host.poke(LENGTH, &4u32.to_le_bytes());
        let (data, name, length) = (DATA as i64, NAME as i64, LENGTH as i64);
        let error = |host: &mut GuestMemoryHost, nr, raw| read(host, nr, raw).unwrap_err();
        assert_eq!(error(&mut host, Syscall::Sendto, [3, 0, 7, 0, name, 3]), Errno::EFAULT);
        assert_eq!(error(&mut host, Syscall::Sendto, [3, 0x9000_0000, 7, 0, name, 3]), Errno::EFAULT);
        assert_eq!(error(&mut host, Syscall::Sendto, [3, 1 << 40, 7, 0, name, 3]), Errno::EFAULT);
        assert_eq!(error(&mut host, Syscall::Sendto, [3, data, 7, 0, name, 129]), Errno::EINVAL);
        assert_eq!(error(&mut host, Syscall::Recvfrom, [3, data, 8, 0, name, 0]), Errno::EFAULT);
        // Of an empty buffer nothing is looked at, nor of a length nobody reads.
        let empty = read(&mut host, Syscall::Sendto, [3, 1 << 40, 0, 0, name, 3]).unwrap();
        assert_eq!(empty.args()[1] as usize, empty.region().unwrap().start());
        let unnamed = read(&mut host, Syscall::Recvfrom, [3, data, 8, 0, 0, length + (1 << 40)]).unwrap();
        assert_eq!((unnamed.args()[4], unnamed.args()[5]), (0, 0));
    }

    #[test]
    fn numbers_are_read_as_the_call_takes_them() {
        let nr = Syscall::Pread as u32;
        let raw = [-1i64, 0, 0xffff_ffff_8000_0000u64 as i64, 1 << 40, 0, 0];
        let args = scalar_arguments(nr, &raw, 4).unwrap();
        assert_eq!((args[0], args[2], args[3]), (-1, 0x8000_0000, 1 << 40));
        assert_eq!(scalar_arguments(nr, &[0, 0, 1 << 40, 0, 0, 0], 4), Err(Errno::EINVAL));
        assert_eq!(scalar_arguments(nr, &[0, 0, 1 << 40, 0, 0, 0], 8).unwrap()[2], 1 << 40);
    }
}
