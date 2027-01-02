//! What a program finds in its memory when it starts: its arguments, its
//! environment and a few facts about the computer.
//!
//! They lie there as Unix systems put them on a new program's stack: the number
//! of arguments, a pointer to each and a null pointer, a pointer to each
//! variable and a null pointer, pairs of numbers up to `AT_NULL`, and then the
//! strings. Each word has the width of the program's pointers.
//!
//! WHY the program asks for it: a Wasm program starts without a stack that
//! others can write to. So its startup code (libc's `crt1.c`) asks how large
//! this is, maps as much memory, and has it written there.

use wasm_posix_shared::Errno;

use crate::process::{HostIO, Process, ProcessStrings};

const AT_NULL: u64 = 0;
const AT_PAGESZ: u64 = 6;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;

/// The first argument of a program that was given none. Programs read it
/// without a look at their number.
const NAME_OF_NONE: &[u8] = b"a.out";

/// How much is copied to the program at once.
const PIECE_BYTES: usize = 64 * 1024;

/// Pairs of numbers after the two lists.
const FACTS: usize = 4;

/// How much memory a program with these arguments and variables needs before
/// its first line, if its pointers have `width` bytes.
pub(crate) fn size(argv: &ProcessStrings, environ: &ProcessStrings, width: usize) -> usize {
    let name = if argv.is_empty() { NAME_OF_NONE.len() + 1 } else { 0 };
    let words = 1 + argv.len().max(1) + 1 + environ.len() + 1 + 2 * FACTS;
    words * width + name + argv.as_bytes().len() + environ.as_bytes().len()
}

/// `SYS_STARTUP`: write what `proc` starts with to `address`, if `capacity`
/// bytes there are enough. Returns how many it takes either way.
pub fn sys_startup(proc: &Process, host: &mut dyn HostIO, address: u64, capacity: usize) -> Result<usize, Errno> {
    let width = usize::from(proc.pointer_width);
    let facts: [_; FACTS] = [
        (AT_PAGESZ, 65536), // One Wasm page, as for `sysconf(_SC_PAGESIZE)`.
        (AT_CLKTCK, 100),
        (AT_SECURE, u64::from(proc.secure_exec)),
        (AT_NULL, 0),
    ];
    let size = size(&proc.argv, &proc.environ, width);
    if capacity < size {
        return Ok(size);
    }
    if address == 0 {
        return Err(Errno::EFAULT);
    }
    if address % width as u64 != 0 {
        return Err(Errno::EINVAL);
    }

    let name;
    let argv = if proc.argv.is_empty() {
        name = ProcessStrings::copy_from(&[NAME_OF_NONE])?;
        &name
    } else {
        &proc.argv
    };
    let lists = [argv, &proc.environ];
    let strings: usize = lists.iter().map(|list| list.as_bytes().len()).sum();
    let mut out = Writer { host, pid: proc.pid as i32, address, piece: crate::IoBuffer::try_with_capacity(size.min(PIECE_BYTES))? };
    let mut string_at = address + (size - strings) as u64;
    let mut word = |out: &mut Writer, value: u64| out.write(&value.to_le_bytes()[..width]);
    word(&mut out, argv.len() as u64)?;
    for list in lists {
        for string in list.iter() {
            word(&mut out, string_at)?;
            string_at += string.len() as u64 + 1;
        }
        word(&mut out, 0)?;
    }
    for (kind, value) in facts {
        word(&mut out, kind)?;
        word(&mut out, value)?;
    }
    for list in lists {
        out.write(list.as_bytes())?;
    }
    out.flush()?;
    Ok(size)
}

/// Copies to the program in pieces: a call of the host for each string would
/// take longer.
struct Writer<'a> {
    host: &'a mut dyn HostIO,
    pid: i32,
    address: u64,
    piece: crate::IoBuffer<u8>,
}

impl Writer<'_> {
    fn write(&mut self, mut bytes: &[u8]) -> Result<(), Errno> {
        while !bytes.is_empty() {
            if self.piece.len() == PIECE_BYTES {
                self.flush()?;
            }
            let (now, later) = bytes.split_at(bytes.len().min(PIECE_BYTES - self.piece.len()));
            self.piece.extend_from_slice(now);
            bytes = later;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        crate::guest_ptr::write_guest_bytes(self.host, self.pid, self.address, &self.piece)?;
        self.address += self.piece.len() as u64;
        self.piece.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::ClockHost;
    use alloc::{vec, vec::Vec};

    fn program(width: u8, argv: &[&[u8]], environ: &[&[u8]]) -> Process {
        let mut proc = Process::new(100);
        proc.pointer_width = width;
        proc.argv = ProcessStrings::copy_from(argv).unwrap();
        proc.environ = ProcessStrings::copy_from(environ).unwrap();
        proc
    }

    /// What the program has at `address` afterwards.
    fn start(proc: &Process, address: u64) -> Vec<u8> {
        let mut host = ClockHost::at(0, 0);
        let size = sys_startup(proc, &mut host, 0, 0).unwrap();
        host.memory = vec![0xff; address as usize + size];
        assert_eq!(sys_startup(proc, &mut host, address, size - 1), Ok(size));
        assert!(host.memory.iter().all(|&byte| byte == 0xff));
        assert_eq!(sys_startup(proc, &mut host, address, size), Ok(size));
        let program = host.memory.split_off(address as usize);
        assert!(host.memory.iter().all(|&byte| byte == 0xff));
        program
    }

    #[test]
    fn a_program_finds_what_a_unix_stack_holds() {
        for width in [4, 8] {
            let mut proc = program(width, &[b"program", b""], &[b"A=\xff"]);
            proc.secure_exec = true;
            let memory = start(&proc, 0x1000);
            let words: Vec<u64> = memory.chunks_exact(width.into()).take(14).map(|word| {
                let mut all = [0; 8];
                all[..word.len()].copy_from_slice(word);
                u64::from_le_bytes(all)
            }).collect();
            let strings = 0x1000 + 14 * u64::from(width);
            assert_eq!(words, [
                2, strings, strings + 8, 0, strings + 9, 0,
                AT_PAGESZ, 65536, AT_CLKTCK, 100, AT_SECURE, 1, AT_NULL, 0,
            ]);
            assert_eq!(&memory[14 * usize::from(width)..], b"program\0\0A=\xff\0");
        }
    }

    #[test]
    fn a_program_without_arguments_has_a_name() {
        let memory = start(&program(4, &[], &[]), 0x1000);
        assert_eq!(memory[..4], 1u32.to_le_bytes());
        assert!(memory.ends_with(b"a.out\0"));
    }

    #[test]
    fn long_strings_arrive_in_pieces() {
        let long = vec![b'x'; 3 * PIECE_BYTES + 5];
        let memory = start(&program(4, &[b"p", &long], &[b"A=1"]), 0x1000);
        assert!(memory.ends_with(&[&b"p\0"[..], &long, b"\0A=1\0"].concat()));
    }

    #[test]
    fn it_needs_room_that_a_program_can_have() {
        let (proc, mut host) = (program(8, &[b"p"], &[]), ClockHost::at(0, 0));
        assert_eq!(sys_startup(&proc, &mut host, 0, 4096), Err(Errno::EFAULT));
        assert_eq!(sys_startup(&proc, &mut host, 0x1004, 4096), Err(Errno::EINVAL));
        // A write would have panicked: the host has no memory for one.
    }
}
