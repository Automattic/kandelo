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

use wasm_posix_shared::abi::extended_syscalls as ext;
use wasm_posix_shared::channel::DATA_SIZE;
use wasm_posix_shared::channel_scalar::{self, ChannelScalarKind};
use wasm_posix_shared::host_abi::{SyscallArgCopyOutLength, SyscallArgDesc, SyscallArgDirection, SyscallArgSize};
use wasm_posix_shared::ioctl_contract::{IoctlArgKind, IoctlDirection, request_contract};
use wasm_posix_shared::kernel_scratch_wire::{
    PRCTL_NAME_BYTES, SOCKADDR_STORAGE_BYTES, SOCKET_OPTION_INPUT_MAX_BYTES, SOCKET_OPTION_MAX_BYTES,
};
use wasm_posix_shared::platform_limits::{
    MAX_REPORTABLE_TRANSFER_BYTES, NAME_MAX_BYTES, NGROUPS_MAX, PROCESS_METADATA_ENTRY_MAX_BYTES,
    XATTR_SIZE_MAX_BYTES,
};
use wasm_posix_shared::prctl::{PR_GET_NAME, PR_SET_NAME};
use wasm_posix_shared::{Errno, ProcessMemoryAccess, Syscall};

use crate::IoBuffer;
use crate::channel_scratch::ChannelScratchRegion;
use crate::guest_ptr::{access, check_writable};
use crate::process::HostIO;

/// No system call has more address arguments than this.
const MAX_COPIES: usize = 3;

/// An address argument and the kernel's copy of what it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copied {
    desc: SyscallArgDesc,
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

pub fn address(raw: i64, pointer_width: u8) -> Result<u64, Errno> {
    unsigned(raw, pointer_width).ok_or(Errno::EFAULT)
}

/// A length that a program passes. More than the kernel can address is more
/// than any call takes.
pub fn length(raw: i64, pointer_width: u8) -> Result<usize, Errno> {
    let length = unsigned(raw, pointer_width).ok_or(Errno::EINVAL)?;
    Ok(usize::try_from(length).unwrap_or(usize::MAX))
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
    match (Syscall::from_u32(nr), index) {
        (Some(Syscall::Recvfrom), 4)
        | (Some(Syscall::Accept | Syscall::Getsockname | Syscall::Getpeername), 1) => {
            Some(SOCKADDR_STORAGE_BYTES as usize)
        }
        (Some(Syscall::Getsockopt), 3) => Some(SOCKET_OPTION_MAX_BYTES as usize),
        (None, 1) if nr == ext::SYS_ACCEPT4 => Some(SOCKADDR_STORAGE_BYTES as usize),
        _ => None,
    }
}

/// The most bytes a call can use of a buffer that the program may make any
/// size. A program that offers more offers this much.
fn largest_use(nr: u32, index: usize) -> Option<usize> {
    match (Syscall::from_u32(nr), nr, index) {
        (Some(Syscall::Readdir), _, 2) => Some(NAME_MAX_BYTES),
        (Some(Syscall::GetEnv), _, 1) => Some(PROCESS_METADATA_ENTRY_MAX_BYTES),
        // May say less than it could: the program asks again.
        (Some(Syscall::Getdents64), _, 1) => Some(DATA_SIZE),
        (_, ext::SYS_GETXATTR | ext::SYS_LGETXATTR | ext::SYS_FGETXATTR, 2)
        | (_, ext::SYS_LISTXATTR | ext::SYS_LLISTXATTR | ext::SYS_FLISTXATTR, 1) => Some(XATTR_SIZE_MAX_BYTES),
        (_, ext::SYS_MQ_TIMEDRECEIVE, 1) => Some(MAX_REPORTABLE_TRANSFER_BYTES),
        _ => None,
    }
}

/// Refuse an argument larger than the call could use, before it is copied.
fn check_size(nr: u32, index: usize, size: usize) -> Result<(), Errno> {
    let (limit, error) = match (Syscall::from_u32(nr), nr, index) {
        (Some(Syscall::Sendto), _, 4) | (Some(Syscall::Connect | Syscall::Bind), _, 1) => {
            (SOCKADDR_STORAGE_BYTES as usize, Errno::EINVAL)
        }
        (Some(Syscall::Setsockopt), _, 3) => (SOCKET_OPTION_INPUT_MAX_BYTES as usize, Errno::EINVAL),
        (Some(Syscall::Setgroups), _, 1) => (NGROUPS_MAX * 4, Errno::EINVAL),
        (_, ext::SYS_SETXATTR | ext::SYS_LSETXATTR | ext::SYS_FSETXATTR, 2) => (XATTR_SIZE_MAX_BYTES, Errno::E2BIG),
        _ => (MAX_REPORTABLE_TRANSFER_BYTES, Errno::EINVAL),
    };
    if size > limit { Err(error) } else { Ok(()) }
}

/// The address argument of a call whose second argument says what it does:
/// `ioctl` and `prctl`. Fills in the numbers that depend on it. `None` for a
/// call that takes only numbers.
fn argument_of_request(
    nr: u32,
    raw: &[i64; 6],
    args: &mut [i64; 6],
    pointer_width: u8,
) -> Result<Option<SyscallArgDesc>, Errno> {
    let desc = |arg_index, direction, size| SyscallArgDesc {
        arg_index,
        direction,
        size: SyscallArgSize::Fixed { size },
        nullable: false,
        required: true,
        copy_out_length: None,
    };
    if Syscall::from_u32(nr) == Some(Syscall::Ioctl) {
        let contract = request_contract(raw[1] as u32);
        (args[2], args[3]) = (0, 0);
        // A request nobody knows still reaches its device, which refuses it.
        let Some(contract) = contract else { return Ok(None) };
        let size = contract.size_for_pointer_width(pointer_width).ok_or(Errno::EOVERFLOW)?;
        let direction = match (contract.arg_kind, contract.direction) {
            (IoctlArgKind::None, _) => return Ok(None),
            (IoctlArgKind::ScalarI32, _) => {
                // An `int`: the rest of the word may hold anything.
                args[2] = i64::from(raw[2] as u32);
                return Ok(None);
            }
            (_, IoctlDirection::None) => return Err(Errno::EIO),
            (_, IoctlDirection::In) => SyscallArgDirection::In,
            (_, IoctlDirection::Out) => SyscallArgDirection::Out,
            (_, IoctlDirection::InOut) => SyscallArgDirection::InOut,
        };
        args[3] = i64::from(size);
        return Ok(Some(desc(2, direction, size)));
    }
    let direction = match raw[0] as u32 {
        PR_SET_NAME => SyscallArgDirection::In,
        PR_GET_NAME => SyscallArgDirection::Out,
        _ => {
            args[1] = i64::from(raw[1] as u32);
            return Ok(None);
        }
    };
    Ok(Some(desc(1, direction, PRCTL_NAME_BYTES)))
}

fn takes_a_request(nr: u32) -> bool {
    nr == Syscall::Ioctl as u32 || nr == ext::SYS_PRCTL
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
        let own;
        let descs = if takes_a_request(nr) {
            own = argument_of_request(nr, &raw, &mut request.args, pointer_width)?;
            own.as_slice()
        } else {
            wasm_posix_shared::host_abi::request_arg_descriptor(nr).map_or(&[][..], |descriptor| descriptor.args)
        };
        if nr == ext::SYS_SCHED_GETAFFINITY && (request.args[1] < 4 || request.args[1] % 4 != 0) {
            return Err(Errno::EINVAL);
        }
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
                SyscallArgSize::KernelDereferenced => {
                    request.args[index] = address(raw[index], pointer_width)? as i64;
                    continue;
                }
                SyscallArgSize::Arg { arg_index, multiplier, add } => {
                    let count = &mut request.args[arg_index as usize];
                    if let Some(most) = largest_use(nr, index) {
                        // A size, which may be more than an `i64` holds.
                        *count = (*count as u64).min(most as u64) as i64;
                    }
                    let count = usize::try_from(*count).map_err(|_| Errno::EINVAL)?;
                    let length = count
                        .checked_mul(multiplier as usize)
                        .and_then(|length| length.checked_add(add as usize))
                        .ok_or(Errno::EINVAL)?;
                    match desc.copy_out_length {
                        // It never holds more entries than that.
                        Some(SyscallArgCopyOutLength::ReturnValue { multiplier, max_value }) => {
                            length.min(max_value as usize * multiplier as usize)
                        }
                        _ => length,
                    }
                }
                SyscallArgSize::Deref { arg_index } => lengths[arg_index as usize].unwrap_or(0) as usize,
                SyscallArgSize::Fixed { size } => size as usize,
                SyscallArgSize::ProcessLayout { wasm32_size, wasm64_size } => {
                    if pointer_width == 4 { wasm32_size as usize } else { wasm64_size as usize }
                }
                SyscallArgSize::CString { max_bytes, too_long_errno } => {
                    let at = address(raw[index], pointer_width)?;
                    if at == 0 && !desc.required {
                        request.args[index] = 0;
                        continue;
                    }
                    let too_long = Errno::from_u32(too_long_errno).ok_or(Errno::EIO)?;
                    let offset = request.data.len() * 8;
                    let size = request.read_string(host, pid, at, max_bytes as usize, too_long)?;
                    request.copies[copied] = Some(Copied { desc: *desc, address: at, offset, size });
                    copied += 1;
                    continue;
                }
            };
            // An empty buffer's address is not looked at.
            let ignored = length == 0 && matches!(desc.size, SyscallArgSize::Arg { .. });
            let mut at = if ignored { 0 } else { address(raw[index], pointer_width)? };
            if nr == ext::SYS_SCHED_GETAFFINITY
                && (at == 0 || host.proc_validate_range(pid, at, length, ProcessMemoryAccess::Write) < 0)
            {
                // Whether the task exists comes first. No program has the last
                // byte of all memory, so writing the answer there fails.
                at = u64::MAX;
            } else if at == 0 && !ignored {
                if desc.required {
                    return Err(Errno::EFAULT);
                }
                request.args[index] = 0;
                continue;
            }
            check_size(nr, index, length)?;
            if at != u64::MAX && desc.direction != SyscallArgDirection::In {
                check_writable(host, pid, at, length)?;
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
            request.copies[copied] = Some(Copied { desc: *desc, address: at, offset, size: length });
            copied += 1;
        }
        if Syscall::from_u32(nr) == Some(Syscall::SetEnv)
            && request.copies.iter().flatten().map(|copy| copy.size).sum::<usize>() > PROCESS_METADATA_ENTRY_MAX_BYTES + 1
        {
            return Err(Errno::E2BIG);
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

    /// Copy the string at `at`, which with its NUL has at most `limit` bytes.
    /// Returns its size.
    fn read_string(
        &mut self,
        host: &mut dyn HostIO,
        pid: i32,
        at: u64,
        limit: usize,
        too_long: Errno,
    ) -> Result<usize, Errno> {
        // Divides the size of a page, which is the least a program has: what
        // follows the string's end may not be there.
        const STEP: usize = 256;
        if at == 0 {
            return Err(Errno::EFAULT);
        }
        let start = self.data.len() * 8;
        let mut size = 0;
        while size < limit {
            let from = at.checked_add(size as u64).ok_or(Errno::EFAULT)?;
            let step = (STEP - (from % STEP as u64) as usize).min(limit - size);
            let words = (start + size + step).div_ceil(8);
            self.data.try_reserve(words - self.data.len())?;
            self.data.resize(words, 0);
            let bytes = &mut self.bytes_mut()[start + size..start + size + step];
            if host.proc_read_bytes(pid, from, bytes) < 0 {
                return Err(Errno::EFAULT);
            }
            if let Some(end) = bytes.iter().position(|&byte| byte == 0) {
                size += end + 1;
                // The next copy follows this one.
                self.data.truncate((start + size).div_ceil(8));
                return Ok(size);
            }
            size += step;
        }
        Err(too_long)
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

    /// Fail as [`Self::write_results`] would. [`Self::read`] did so when the
    /// call started, but one that waited since may find its memory changed.
    pub fn check_results(&self, host: &mut dyn HostIO, pid: u32) -> Result<(), Errno> {
        for copy in self.copies.iter().flatten() {
            if copy.desc.direction != SyscallArgDirection::In && copy.address != u64::MAX {
                check_writable(host, pid as i32, copy.address, copy.size)?;
            }
        }
        Ok(())
    }

    /// Copy the results of the call to the program. `result` is what it
    /// returned, or `None` if it failed. An `ioctl` that failed or has to wait
    /// still says how far it got.
    pub fn write_results(&self, host: &mut dyn HostIO, pid: u32, result: Option<i64>) -> Result<(), Errno> {
        for copy in self.copies.iter().flatten() {
            let size = match (copy.desc.direction, copy.desc.size, result) {
                (SyscallArgDirection::In, ..) => continue,
                (SyscallArgDirection::InOut, ..) if takes_a_request(self.nr) => copy.size,
                (.., None) => continue,
                (SyscallArgDirection::InOut, ..) => copy.size,
                (SyscallArgDirection::Out, size, Some(result)) => {
                    let result = usize::try_from(result).unwrap_or(0);
                    copy.size.min(match (copy.desc.copy_out_length, size) {
                        (Some(SyscallArgCopyOutLength::U32Field { arg_index, offset }), _) => {
                            self.word_of(arg_index, offset)? as usize
                        }
                        (Some(SyscallArgCopyOutLength::ReturnValue { multiplier, .. }), _) => {
                            result.saturating_mul(multiplier as usize)
                        }
                        // A datagram may be longer than the room for it.
                        (None, SyscallArgSize::Arg { .. }) => result,
                        (None, SyscallArgSize::Deref { arg_index }) => self.word_of(arg_index, 0)? as usize,
                        (None, _) => copy.size,
                    })
                }
            };
            let bytes = &self.bytes()[copy.offset..copy.offset + size];
            if size != 0 {
                access(host.proc_write_bytes(pid as i32, copy.address, bytes))?;
            }
        }
        Ok(())
    }

    /// The kernel's copy of what argument `index` names, if it names something.
    pub fn argument(&self, index: u8) -> Option<&[u8]> {
        let copy = self.copies.iter().flatten().find(|copy| copy.desc.arg_index == index)?;
        self.bytes().get(copy.offset..copy.offset + copy.size)
    }

    fn word_of(&self, index: u8, offset: u32) -> Result<u32, Errno> {
        let offset = offset as usize;
        let word = self.argument(index).and_then(|bytes| bytes.get(offset..offset + 4)).ok_or(Errno::EIO)?;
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
    fn a_wasm32_program_passes_an_address_from_two_gib_on_with_or_without_a_sign() {
        const HIGH: u64 = 0x8000_1000;
        for raw in [HIGH as i64, HIGH as u32 as i32 as i64] {
            assert_eq!((address(raw, 4), length(raw, 4)), (Ok(HIGH), Ok(HIGH as usize)));
        }
        let wide = 0x1_0000_4000;
        assert_eq!((address(wide, 4), length(wide, 4)), (Err(Errno::EFAULT), Err(Errno::EINVAL)));
        assert_eq!((address(wide, 8), address(-1, 8)), (Ok(wide as u64), Ok(u64::MAX)));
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

    #[test]
    fn a_string_ends_where_the_program_ended_it() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        let long = [b'a'; 700];
        host.poke(0x10f0, &long);
        let request = read(&mut host, Syscall::Open, [0x10f0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(request.argument(0).unwrap(), [&long[..], b"\0"].concat());
        // The last string of the program's memory, and one that does not end in it.
        host.poke(0x3ffb, b"/etc\0");
        assert_eq!(read(&mut host, Syscall::Open, [0x3ffb, 0, 0, 0, 0, 0]).unwrap().argument(0).unwrap(), b"/etc\0");
        host.poke(0x3fff, b"c");
        assert_eq!(read(&mut host, Syscall::Open, [0x3ffb, 0, 0, 0, 0, 0]), Err(Errno::EFAULT));
        assert_eq!(read(&mut host, Syscall::Open, [0; 6]), Err(Errno::EFAULT));
        let mut host = GuestMemoryHost::new(0, 0x4000);
        host.poke(0x1000, &[b'a'; 4096]);
        assert_eq!(read(&mut host, Syscall::Open, [0x1000, 0, 0, 0, 0, 0]), Err(Errno::ENAMETOOLONG));
        // The dispatcher checks that copies follow each other.
        host.poke(0x2000, b"name\0");
        let pair = read(&mut host, Syscall::Rename, [0x2000, 0x2000, 0, 0, 0, 0]).unwrap();
        assert_eq!((pair.args()[1] - pair.args()[0], pair.region().unwrap().end().unwrap()), (8, pair.args()[0] as usize + 16));
        // Two strings that are one entry.
        host.poke(0x2ffb, b"X\0");
        assert_eq!(read(&mut host, Syscall::SetEnv, [0x2ffb, 0x3000, 1, 0, 0, 0]).unwrap().argument(1).unwrap(), b"\0");
    }

    #[test]
    fn what_an_ioctl_takes_depends_on_the_request() {
        use wasm_posix_shared::ioctl_contract::IOCTL_REQUEST_CONTRACTS;
        let mut host = GuestMemoryHost::new(0, 0x4000);
        host.poke(DATA, &[7; 64]);
        let find = |kind, direction| {
            IOCTL_REQUEST_CONTRACTS.iter()
                .find(|contract| contract.arg_kind == kind && contract.direction == direction
                    && contract.wasm32_size.is_some_and(|size| size <= 64))
                .unwrap()
        };
        let mut call = |request: u32, argument: i64| {
            read(&mut host, Syscall::Ioctl, [3, i64::from(request as i32), argument, 99, 0, 0])
        };
        let numbers = |request: GuestRequest| (request.args()[2], request.args()[3], request.copies[0].is_some());
        assert_eq!(numbers(call(0xdead_beef, DATA as i64).unwrap()), (0, 0, false), "nobody knows it");
        let none = find(IoctlArgKind::None, IoctlDirection::None).request;
        assert_eq!(numbers(call(none, DATA as i64).unwrap()), (0, 0, false));
        let number = find(IoctlArgKind::ScalarI32, IoctlDirection::None).request;
        assert_eq!(numbers(call(number, 5 | 1 << 40).unwrap()), (5, 0, false));
        let both = find(IoctlArgKind::Pointer, IoctlDirection::InOut);
        assert_eq!(call(both.request, 0), Err(Errno::EFAULT));
        let mut request = call(both.request, DATA as i64).unwrap();
        assert_eq!(request.args()[3], i64::from(both.wasm32_size.unwrap()));
        assert_eq!(request.argument(2).unwrap()[..4], [7; 4]);
        request.bytes_mut()[0] = 9;
        request.write_results(&mut host, 1, None).unwrap();
        assert_eq!(host.peek(DATA, 1), [9], "a failed one says how far it got");
    }

    #[test]
    fn a_program_names_its_thread_with_an_address_and_nothing_else() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        host.poke(DATA, b"worker\0");
        let mut call = |option: u32, argument| {
            GuestRequest::read(&mut host, 1, 4, ext::SYS_PRCTL, &[i64::from(option), argument, 0, 0, 0, 0])
        };
        assert_eq!(call(PR_SET_NAME, DATA as i64).unwrap().argument(1).unwrap()[..7], *b"worker\0");
        assert_eq!(call(PR_GET_NAME, 0), Err(Errno::EFAULT));
        assert_eq!(call(1, 1 << 40 | 9).unwrap().args()[1], 9);
    }

    #[test]
    fn a_result_is_as_long_as_the_call_says() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        // Counts groups, not bytes, and has no room for more than there can be.
        let count = NGROUPS_MAX as i64 * 8;
        let mut groups = read(&mut host, Syscall::Getgroups, [count, DATA as i64, 0, 0, 0, 0]).unwrap();
        assert_eq!((groups.args()[0], groups.argument(1).unwrap().len()), (count, NGROUPS_MAX * 4));
        groups.bytes_mut().fill(5);
        groups.write_results(&mut host, 1, Some(2)).unwrap();
        assert_eq!(host.peek(DATA, 12), [5, 5, 5, 5, 5, 5, 5, 5, 0, 0, 0, 0]);
        // More room than a list of names can take.
        let list = [DATA as i64, 0x3000, -1, 0, 0, 0];
        host.poke(DATA, b"/\0");
        assert_eq!(GuestRequest::read(&mut host, 1, 8, ext::SYS_LISTXATTR, &list), Err(Errno::EFAULT));
        let list = [DATA as i64, 0x3000, 16, 0, 0, 0];
        assert_eq!(GuestRequest::read(&mut host, 1, 8, ext::SYS_LISTXATTR, &list).unwrap().args()[2], 16);
        let value = [DATA as i64, DATA as i64, 0x3000, XATTR_SIZE_MAX_BYTES as i64 + 1, 0, 0];
        assert_eq!(GuestRequest::read(&mut host, 1, 8, ext::SYS_SETXATTR, &value), Err(Errno::E2BIG));
    }

    #[test]
    fn an_unknown_task_matters_more_than_where_its_processors_go() {
        let mut host = GuestMemoryHost::new(0, 0x4000);
        let mut call = |size, at| GuestRequest::read(&mut host, 1, 4, ext::SYS_SCHED_GETAFFINITY, &[0, size, at, 0, 0, 0]);
        assert_eq!(call(3, DATA as i64), Err(Errno::EINVAL));
        for nowhere in [0, 0x9000] {
            let request = call(4, nowhere).unwrap();
            assert_eq!(request.write_results(&mut GuestMemoryHost::new(0, 0x4000), 1, Some(4)), Err(Errno::EFAULT));
        }
    }

    #[test]
    fn every_described_call_fits() {
        use wasm_posix_shared::host_abi::SYSCALL_ARG_DESCRIPTORS;
        for call in SYSCALL_ARG_DESCRIPTORS {
            let copies = call.args.iter().filter(|desc| desc.size != SyscallArgSize::KernelDereferenced).count();
            assert!(copies <= MAX_COPIES, "{}", call.syscall_number);
            for desc in call.args {
                if matches!(desc.size, SyscallArgSize::Deref { .. }) {
                    assert!(largest_result(call.syscall_number, desc.arg_index as usize).is_some(), "{}", call.syscall_number);
                }
            }
        }
    }
}
