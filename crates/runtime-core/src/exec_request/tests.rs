use super::*;
use crate::process::test_host::GuestMemoryHost;
use alloc::vec;
use wasm_posix_shared::flags::{O_DIRECTORY, O_RDONLY};
use wasm_posix_shared::platform_limits::{
    ARG_MAX_BYTES, PATH_MAX_BYTES, TEXT_PIECE_BYTES,
};

const PAGE: u64 = 4096;
const PATH: u64 = PAGE;
const ARGV: u64 = 3 * PAGE;
const ENVP: u64 = 13 * PAGE;
const STRINGS: u64 = 23 * PAGE;

fn strings(values: &ProcessStrings) -> Vec<&[u8]> {
    values.iter().map(|value| &value[..]).collect()
}

/// A caller whose memory has pages only where the test says so.
struct Caller {
    proc: Process,
    guest: GuestMemoryHost,
    next_string: u64,
}

impl Caller {
    fn new(pointer_width: u8) -> Self {
        let mut proc = Process::new(7);
        proc.pointer_width = pointer_width;
        let mut caller =
            Self { proc, guest: GuestMemoryHost::new(PAGE, 0x100_0000), next_string: STRINGS };
        caller.guest.poke(PATH, b"/bin/next\0");
        caller
    }

    fn string(&mut self, bytes: &[u8]) -> u64 {
        let addr = self.next_string;
        self.guest.poke(addr, bytes);
        self.guest.poke(addr + bytes.len() as u64, &[0]);
        self.next_string += bytes.len() as u64 + 1;
        addr
    }

    fn list(&mut self, at: u64, strings: &[u64]) {
        let width = self.proc.pointer_width as usize;
        for (index, string) in strings.iter().chain(&[0]).enumerate() {
            self.guest.poke(at + (index * width) as u64, &string.to_le_bytes()[..width]);
        }
    }

    fn read(&mut self, argv: u64, envp: u64) -> Result<ExecRequest, Errno> {
        self.read_at(AT_FDCWD, PATH, argv, envp, 0)
    }

    fn read_at(
        &mut self, dirfd: i32, path: u64, argv: u64, envp: u64, flags: u32,
    ) -> Result<ExecRequest, Errno> {
        let arguments = ExecArguments { dirfd, path, argv, envp, flags };
        ExecRequest::read(&self.proc, &mut self.guest, 7, arguments)
    }

    fn name_of(&mut self, dirfd: i32, path: &[u8], flags: u32) -> Result<Vec<u8>, Errno> {
        let path = self.string(path);
        self.read_at(dirfd, path, 0, 0, flags).map(|request| request.name)
    }

    fn open(&mut self, file_type: FileType, path: &[u8]) -> i32 {
        let file = self.proc.ofd_table.create(file_type, O_RDONLY | O_DIRECTORY, 5, path.to_vec());
        self.proc.fd_table.alloc(crate::fd::OpenFileDescRef(file), 0).unwrap()
    }
}

#[test]
fn reads_both_lists_with_either_pointer_width() {
    for width in [4, 8] {
        let mut caller = Caller::new(width);
        let long = vec![b'a'; 3 * PAGE as usize + 5];
        let argv = [
            caller.string("héllo🙂".as_bytes()),
            caller.string(b""),
            caller.string(&[0xdf, 0xff]),
            caller.string(&long),
        ];
        let envp = [caller.string(b"A=1")];
        // Neither list starts where a pointer would be aligned, and the first
        // one crosses a page.
        caller.list(ARGV + PAGE - 7, &argv);
        caller.list(ENVP + 1, &envp);
        let request = caller.read(ARGV + PAGE - 7, ENVP + 1).unwrap();
        assert_eq!(request.path, b"/bin/next");
        assert_eq!(
            strings(&request.argv),
            [&b"h\xc3\xa9llo\xf0\x9f\x99\x82"[..], b"", &[0xdf, 0xff], &long]
        );
        assert_eq!(strings(&request.envp), [b"A=1"]);
    }
}

#[test]
fn a_null_list_is_empty() {
    let request = Caller::new(4).read(0, 0).unwrap();
    assert!(request.argv.is_empty() && request.envp.is_empty());
}

#[test]
fn strings_may_end_where_the_memory_ends() {
    let mut caller = Caller::new(4);
    let end = PAGE + caller.guest.memory.len() as u64;
    caller.guest.poke(end - 3, b"/x\0");
    assert_eq!(caller.read_at(AT_FDCWD, end - 3, 0, 0, 0).unwrap().path, b"/x");
    // Without its NUL the string runs into memory that is not there.
    caller.guest.poke(end - 1, b"y");
    assert_eq!(caller.read_at(AT_FDCWD, end - 3, 0, 0, 0).err(), Some(Errno::EFAULT));
    caller.list(ARGV, &[end - 1]);
    assert_eq!(caller.read(ARGV, 0).err(), Some(Errno::EFAULT));
}

#[test]
fn addresses_the_caller_does_not_have_are_refused() {
    let mut caller = Caller::new(8);
    let end = PAGE + caller.guest.memory.len() as u64;
    assert_eq!(caller.read_at(AT_FDCWD, 0, 0, 0, 0).err(), Some(Errno::EFAULT));
    for bad in [1, end, u64::MAX - 8, u64::MAX] {
        assert_eq!(caller.read_at(AT_FDCWD, bad, 0, 0, 0).err(), Some(Errno::EFAULT), "path {bad:#x}");
        assert_eq!(caller.read(bad, 0).err(), Some(Errno::EFAULT), "argv {bad:#x}");
        assert_eq!(caller.read(0, bad).err(), Some(Errno::EFAULT), "envp {bad:#x}");
        caller.list(ARGV, &[bad]);
        assert_eq!(caller.read(ARGV, 0).err(), Some(Errno::EFAULT), "string {bad:#x}");
    }
    // A list with no end.
    caller.guest.poke(end - 8, &STRINGS.to_le_bytes());
    assert_eq!(caller.read(end - 8, 0).err(), Some(Errno::EFAULT));
}

#[test]
fn a_path_is_limited_with_its_nul() {
    let mut caller = Caller::new(4);
    let longest = vec![b'a'; PATH_MAX_BYTES - 1];
    let path = caller.string(&longest);
    assert_eq!(caller.read_at(AT_FDCWD, path, 0, 0, 0).unwrap().path, longest);
    let path = caller.string(&[&longest[..], b"b"].concat());
    assert_eq!(caller.read_at(AT_FDCWD, path, 0, 0, 0).err(), Some(Errno::ENAMETOOLONG));
}

#[test]
fn only_all_strings_together_are_limited() {
    for width in [4, 8] {
        let mut caller = Caller::new(width);
        // One pointer and two null pointers, and the zero byte.
        let longest = vec![b'a'; ARG_MAX_BYTES - 3 * usize::from(width) - 1];
        let fits = caller.string(&longest);
        let over = caller.string(&[&longest[..], b"b"].concat());
        caller.list(ARGV, &[fits]);
        assert_eq!(strings(&caller.read(ARGV, 0).unwrap().argv), [longest]);
        caller.list(ARGV, &[over]);
        assert_eq!(caller.read(ARGV, 0).err(), Some(Errno::E2BIG));

        // Their number has no limit of its own.
        let empty = caller.string(b"");
        let most = (ARG_MAX_BYTES - 2 * usize::from(width)) / (usize::from(width) + 1);
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        for environment in [false, true] {
            let read = |caller: &mut Caller| {
                if environment { caller.read(0, ARGV) } else { caller.read(ARGV, 0) }
            };
            caller.list(ARGV, &vec![empty; most]);
            let request = read(&mut caller).unwrap();
            assert_eq!(request.argv.len() + request.envp.len(), most);
            // The kernel holds little more than the strings: two credits a byte.
            assert!(crate::io_buffer::IO_MEMORY.usage().0 - held <= 4 * most + 1024);
            drop(request);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
            caller.list(ARGV, &vec![empty; most + 1]);
            assert_eq!(read(&mut caller).err(), Some(Errno::E2BIG));
        }
    }
}

#[test]
fn both_lists_share_arg_max_and_count_pointers() {
    // 4096 strings of 1016 bytes: they fit with 4-byte pointers only.
    for (width, fits) in [(4, true), (8, false)] {
        let mut caller = Caller::new(width);
        let string = caller.string(&[b'x'; 1016]);
        caller.list(ARGV, &vec![string; 4096]);
        assert_eq!(caller.read(ARGV, 0).is_ok(), fits, "{width}");
        // The environment counts against the same limit.
        let rest = ARG_MAX_BYTES - 8 - 4096 * (4 + 1017);
        let more = caller.string(&vec![b'y'; rest]);
        caller.list(ENVP, &[more]);
        assert_eq!(caller.read(ARGV, ENVP).err(), Some(Errno::E2BIG), "{width}");
    }
}

#[test]
fn the_name_follows_the_directory_the_path_starts_from() {
    let mut caller = Caller::new(4);
    let directory = caller.open(FileType::Directory, b"/opt/tools");
    let file = caller.open(FileType::Regular, b"/opt/program");
    let nameless = caller.open(FileType::Pipe, b"");
    let name = |bytes: &[u8]| Ok(bytes.to_vec());

    assert_eq!(caller.name_of(AT_FDCWD, b"/a/../b", 0), name(b"/a/../b"));
    assert_eq!(caller.name_of(AT_FDCWD, b"./x/../next", 0), name(b"./x/../next"));
    assert_eq!(caller.name_of(directory, b"./next", 0), name(b"/opt/tools/next"));
    assert_eq!(caller.name_of(-1, b"/bin/next", 0), name(b"/bin/next"));
    assert_eq!(caller.name_of(file, b"next", 0), Err(Errno::ENOTDIR));
    assert_eq!(caller.name_of(99, b"next", 0), Err(Errno::EBADF));

    assert_eq!(caller.name_of(file, b"", AT_EMPTY_PATH), name(b"/opt/program"));
    assert_eq!(caller.name_of(99, b"", AT_EMPTY_PATH), Err(Errno::EBADF));
    assert_eq!(caller.name_of(nameless, b"", AT_EMPTY_PATH), Err(Errno::ENOENT));
    assert_eq!(caller.name_of(file, b"", 0), Err(Errno::ENOENT));
}

#[test]
fn a_request_hands_out_its_entries_in_order() {
    let mut caller = Caller::new(4);
    let program = caller.string(b"next");
    caller.list(ARGV, &[program]);
    let request = caller.read(ARGV, 0).unwrap();
    assert_eq!(request.entry(process_metadata_contract::KIND_ARGV, 0), Ok(Some(&b"next"[..])));
    assert_eq!(request.entry(process_metadata_contract::KIND_ARGV, 1), Ok(None));
    assert_eq!(request.entry(process_metadata_contract::KIND_ENVIRONMENT, 0), Ok(None));
    assert_eq!(request.entry(process_metadata_contract::KIND_EXEC_NAME, 0), Ok(Some(&b"/bin/next"[..])));
    assert_eq!(request.entry(process_metadata_contract::KIND_EXEC_NAME, 1), Ok(None));
    assert_eq!(request.entry(process_metadata_contract::KIND_EXEC_REFUSAL, 0), Ok(None));
    assert_eq!(request.entry(9, 0), Err(Errno::EINVAL));
}

#[test]
fn a_name_longer_than_one_transfer_comes_in_pieces() {
    let mut caller = Caller::new(4);
    let deep = b"/deep".repeat(20_000);
    let directory = caller.open(FileType::Directory, &deep);
    let path = caller.string(b"next");
    let request = caller.read_at(directory, path, 0, 0, 0).unwrap();
    let pieces: Vec<&[u8]> = (0..)
        .map_while(|index| request.entry(process_metadata_contract::KIND_EXEC_NAME, index).unwrap())
        .collect();
    assert_eq!(pieces.len(), 2);
    assert!(pieces.iter().all(|piece| piece.len() <= TEXT_PIECE_BYTES));
    assert_eq!(pieces.concat(), [&deep[..], b"/next"].concat());
}
