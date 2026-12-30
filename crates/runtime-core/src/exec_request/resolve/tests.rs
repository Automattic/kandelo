use super::super::{ExecRequest, process_owner};
use super::*;
use crate::process::ProcessStrings;
use crate::syscalls::tests::MockHostIO;
use alloc::{format, vec, vec::Vec};
use wasm_posix_shared::flags::AT_FDCWD;
use wasm_posix_shared::{ABI_VERSION, platform_limits, process_metadata_contract as kind};

struct Computer {
    table: ProcessTable,
    host: MockHostIO,
    pid: u32,
}

impl Computer {
    /// `/bin/program` can run and `/bin/text` cannot.
    fn new() -> Self {
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let mut host = MockHostIO::new();
        let program = wat::parse_str(format!(
            r#"(module (func (export "__abi_version") (result i32) i32.const {ABI_VERSION}))"#
        ))
        .unwrap();
        host.add_executable(b"/bin/program", 0o755, &program);
        host.add_executable(b"/bin/text", 0o755, b"echo no\n");
        Self { table, host, pid }
    }

    fn script(&mut self, path: &str, line: &str) {
        self.host.add_executable(path.as_bytes(), 0o755, format!("#!{line}\nbody\n").as_bytes());
    }

    fn ask(&mut self, path: &str, argv: &[&str]) -> u32 {
        let proc = self.table.get_mut(self.pid).unwrap();
        let argv = ProcessStrings::copy_from(argv).unwrap();
        let envp = ProcessStrings::copy_from(&["A=1"]).unwrap();
        let owner = process_owner(proc, proc.pid);
        let path = path.as_bytes().to_vec();
        let request = ExecRequest::new(proc, owner, AT_FDCWD, path, 0, argv, envp).unwrap();
        proc.exec_requests.insert(request)
    }

    fn resolve(&mut self, token: u32) -> Result<u32, Errno> {
        self.table.resolve_exec_request(&mut self.host, self.pid, token, ABI_VERSION)
    }

    fn entries(&self, token: u32, kind: u32) -> Vec<&str> {
        let request = self.table.get(self.pid).unwrap().exec_requests.get(token).unwrap();
        (0..)
            .map_while(|index| request.entry(kind, index).unwrap())
            .map(|entry| core::str::from_utf8(entry).unwrap())
            .collect()
    }

    /// The files opened so far that are still held.
    fn held(&self) -> Vec<&str> {
        let mut held: Vec<_> = self
            .host
            .handle_paths
            .iter()
            .filter(|(handle, _)| !self.host.closed_handles.contains(handle))
            .map(|(_, path)| core::str::from_utf8(path).unwrap())
            .collect();
        held.sort();
        held
    }

    fn argv(&self) -> Vec<&str> {
        let proc = self.table.get(self.pid).unwrap();
        proc.argv.iter().map(|entry| core::str::from_utf8(entry).unwrap()).collect()
    }

    fn commit(&mut self, target: u32) -> Result<(), Errno> {
        self.table.commit_initial_target(&mut self.host, self.pid, target)
    }

    fn assert_nothing_left(&self) {
        let proc = self.table.get(self.pid).unwrap();
        assert!(proc.exec_requests.is_empty());
        assert!(proc.prepared_exec_targets.is_empty());
    }
}

#[test]
fn a_program_is_found_and_gets_its_arguments_when_it_is_committed() {
    let mut computer = Computer::new();
    let token = computer.ask("/bin/program", &["program", "x"]);
    let target = computer.resolve(token).unwrap();
    // Asking again gives the same answer and opens nothing.
    assert_eq!(computer.resolve(token), Ok(target));
    assert_eq!(computer.held(), ["/bin/program"]);
    assert!(computer.argv().is_empty());
    computer.commit(target).unwrap();
    assert_eq!(computer.argv(), ["program", "x"]);
    assert_eq!(computer.table.get(computer.pid).unwrap().environ.len(), 1);
    computer.assert_nothing_left();
}

#[test]
fn a_person_is_told_of_a_program_built_for_another_version() {
    let _table = crate::pty::test_table_lock();
    crate::kmsg::reset_test_ring();
    crate::kmsg::with_ring(|ring| ring.set_clock_baseline(0));
    let mut computer = Computer::new();
    let other = ABI_VERSION - 1;
    let program = wat::parse_str(format!(
        r#"(module (func (export "__abi_version") (result i32) i32.const {other}))"#
    ))
    .unwrap();
    computer.host.add_executable(b"/bin/old\x1b[2J", 0o755, &program);
    let refusal = format!(
        "/bin/old?[2J was built for another version of Kandelo (program ABI {other}, this one has \
         {ABI_VERSION}). Build it again, or install a current copy."
    );
    // Without a terminal, the kernel log and whoever asked for it still say so.
    let token = computer.ask("/bin/old\x1b[2J", &["old"]);
    assert_eq!(computer.resolve(token), Err(Errno::ENOEXEC));
    assert_eq!(computer.entries(token, kind::KIND_EXEC_REFUSAL), [refusal.as_str()]);
    let logged = crate::kmsg::with_ring(|ring| {
        String::from_utf8(ring.read_at(ring.oldest_seq()).unwrap().text.to_vec()).unwrap()
    });
    assert_eq!(logged, format!("pid {}: {refusal}", computer.pid));

    // The host learns that it is this case, and not another refusal.
    for (path, errno) in [("/bin/old\x1b[2J", Errno::EPROTO), ("/bin/text", Errno::ENOEXEC)] {
        let proc = computer.table.get_mut(computer.pid).unwrap();
        let owner = crate::exec_request::process_owner(proc, computer.pid);
        let request = crate::exec_request::ExecRequest::first_program(proc, owner, path.as_bytes()).unwrap().for_host();
        let token = proc.exec_requests.insert(request);
        assert_eq!(computer.resolve(token), Err(errno));
    }

    let terminal = crate::pty::alloc_pty(0, 0).unwrap();
    let pty = crate::pty::get_pty(terminal).unwrap();
    (pty.master_refs, pty.slave_refs) = (1, 1);
    let proc = computer.table.get_mut(computer.pid).unwrap();
    proc.open_descriptor(crate::ofd::FileType::PtySlave, 0, b"/dev/pts/0", 0, |_, _| Ok(terminal as i64)).unwrap();
    let mut screen = || {
        let mut bytes = [0; 512];
        let count = crate::pty::get_pty(terminal).unwrap().master_read(&mut bytes);
        String::from_utf8(bytes[..count].to_vec()).unwrap()
    };
    let token = computer.ask("/bin/old\x1b[2J", &["old"]);
    assert_eq!(computer.resolve(token), Err(Errno::ENOEXEC));
    assert_eq!(screen(), format!("Kandelo: {refusal}\r\n"));
    // A shell that tries again at once does not repeat it, a later one does.
    let token = computer.ask("/bin/old\x1b[2J", &["old"]);
    assert_eq!(computer.resolve(token), Err(Errno::ENOEXEC));
    assert_eq!(screen(), "");
    crate::pty::get_pty(terminal).unwrap().slave_write(b"$ ");
    let token = computer.ask("/bin/old\x1b[2J", &["old"]);
    assert_eq!(computer.resolve(token), Err(Errno::ENOEXEC));
    assert_eq!(screen(), format!("$ Kandelo: {refusal}\r\n"));
    // Nothing about a file that is no program.
    let token = computer.ask("/bin/text", &["text"]);
    assert_eq!(computer.resolve(token), Err(Errno::ENOEXEC));
    assert_eq!(screen(), "");
    crate::pty::free_pty(terminal);
}

#[test]
fn a_commit_installs_the_layout_the_host_made_the_memory_for() {
    use crate::process_layout::Limits;
    let limits = Limits { maximum_pages: 300, threads: 1 };
    let mut computer = Computer::new();
    let program = wat::parse_str(format!(
        r#"(module
            (import "env" "memory" (memory i64 20 16384 shared))
            (global $heap i64 (i64.const 6553600))
            (export "__heap_base" (global $heap))
            (func (export "__abi_version") (result i32) i32.const {ABI_VERSION}))"#
    ))
    .unwrap();
    computer.host.add_executable(b"/bin/wide", 0o755, &program);
    let token = computer.ask("/bin/wide", &["wide"]);
    let target = computer.resolve(token).unwrap();
    let proc = computer.table.get_mut(computer.pid).unwrap();
    let before = (proc.memory.get_brk(), proc.pointer_width);
    let layout = exec_target::lay_out(proc, computer.pid, target, limits).unwrap();
    assert_eq!((layout.pointer_width, layout.initial_pages, layout.maximum_pages), (8, 103, 300));
    // The program that runs now keeps its own until the commit.
    assert_eq!((proc.memory.get_brk(), proc.pointer_width), before);
    let small = Limits { maximum_pages: 102, ..limits };
    assert_eq!(exec_target::lay_out(proc, computer.pid, target, small), Err(Errno::ENOMEM));
    computer.commit(target).unwrap();
    let proc = computer.table.get_mut(computer.pid).unwrap();
    assert_eq!((proc.memory.get_brk(), proc.pointer_width), (103 * 65536, 8));
    assert_eq!(proc.memory.layout_metadata().max_addr, 300 * 65536);
}

#[test]
fn a_program_without_room_for_its_arguments_does_not_replace_another() {
    use crate::process_layout::Limits;
    let mut computer = Computer::new();
    let program = wat::parse_str(format!(
        r#"(module
            (import "env" "memory" (memory 20 16384 shared))
            (global $heap i32 (i32.const 6553600))
            (export "__heap_base" (global $heap))
            (func (export "__abi_version") (result i32) i32.const {ABI_VERSION}))"#
    ))
    .unwrap();
    computer.host.add_executable(b"/bin/small", 0o755, &program);
    // `A=1`, the two lists' words and the four facts take 56 bytes beside it.
    let fits = "x".repeat(2 * 65536 - 57);
    for (argument, answer) in [(fits.clone() + "x", Err(Errno::E2BIG)), (fits, Ok(105))] {
        let token = computer.ask("/bin/small", &[&argument]);
        let target = computer.resolve(token).unwrap();
        let proc = computer.table.get_mut(computer.pid).unwrap();
        // The program and its control area end at page 103.
        let limits = Limits { maximum_pages: 105, threads: 1 };
        let layout = exec_target::lay_out(proc, computer.pid, target, limits);
        assert_eq!(layout.map(|layout| layout.maximum_pages), answer);
        if answer.is_err() {
            assert!(proc.argv.is_empty());
            computer.table.end_exec_request(&mut computer.host, computer.pid, token).unwrap();
            computer.assert_nothing_left();
            continue;
        }
        computer.commit(target).unwrap();
        // It gets them where the check said.
        let proc = computer.table.get(computer.pid).unwrap();
        assert_eq!(crate::startup::sys_startup(proc, &mut computer.host, 0, 0), Ok(2 * 65536));
    }
}

/// What is in the kernel's memory of a program that the host supplies, and what
/// the host gets when it asks for the bytes.
fn supplied(program: &[u8]) -> (Result<usize, (Errno, String)>, Vec<u8>) {
    let mut computer = Computer::new();
    computer.host.add_executable(b"/supplied", 0o755, program);
    let handle = computer.host.host_open(b"/supplied", 0, 0).unwrap();
    let pid = computer.pid;
    let token = computer.table.request_owner_program(&mut computer.host, pid, b"program", Some(handle)).unwrap();
    let target = match computer.resolve(token) {
        Ok(target) => target,
        Err(error) => {
            assert!(computer.held().is_empty());
            return (Err((error, computer.entries(token, kind::KIND_EXEC_REFUSAL)[0].into())), Vec::new());
        }
    };
    let proc = computer.table.get_mut(pid).unwrap();
    let held = exec_target::artifact_bytes(proc, pid, target).unwrap().len();
    assert_eq!(exec_target::size(proc, pid, target), Ok(program.len() as i64));
    let (mut bytes, mut piece) = (Vec::new(), [0; 1000]);
    loop {
        let read = exec_target::copy_out(proc, &mut computer.host, pid, target, bytes.len() as u64, &mut piece);
        match read.unwrap() {
            0 => break,
            count => bytes.extend(&piece[..count]),
        }
    }
    // A commit needs no second look at bytes that nobody changes.
    let reads = computer.host.pread_calls.len();
    computer.commit(target).unwrap();
    assert_eq!(computer.host.pread_calls.len(), reads);
    assert_eq!(computer.held(), ["/supplied"], "it can still be read as /proc/self/exe");
    (Ok(held), bytes)
}

#[test]
fn a_program_that_the_host_supplies_stays_with_the_host() {
    let program = wat::parse_str(format!(
        r#"(module (func (export "__abi_version") (result i32) i32.const {ABI_VERSION})
            (func {}) (data "{}") (@custom ".debug_info" "{}"))"#,
        "nop ".repeat(50_000), "d".repeat(50_000), "x".repeat(50_000),
    ))
    .unwrap();
    let (held, bytes) = supplied(&program);
    assert!(held.unwrap() < 200);
    assert_eq!(bytes, program);
    // Cut off, it is refused like a file, and says what is wrong.
    let (refused, _) = supplied(&program[..program.len() - 1]);
    assert_eq!(refused, Err((Errno::ENOEXEC, "malformed WebAssembly module: unexpected end".into())));
    let (refused, _) = supplied(b"echo no\n");
    assert_eq!(refused, Err((Errno::ENOEXEC, "not a WebAssembly module".into())));
}

#[test]
fn a_program_the_host_holds_is_laid_out_when_it_is_attached() {
    use crate::process_layout::Limits;
    let limits = Limits { maximum_pages: 300, threads: 1 };
    let mut computer = Computer::new();
    let handle = computer.host.host_open(b"/bin/program", 0, 0).unwrap();
    let pid = computer.pid;
    let (proc, locks) = computer.table.process_and_advisory_locks(pid).unwrap();
    let host = &mut computer.host;
    assert_eq!(exec_target::lay_out_host_program(proc, host, limits), Err(Errno::ENOENT));
    exec_target::attach_exe_host_handle(proc, locks, host, handle, b"program").unwrap();
    let layout = exec_target::lay_out_host_program(proc, host, limits).unwrap();
    // It exports no heap base, so its heap starts at the fallback of 16 MiB.
    assert_eq!((layout.initial_pages, layout.channel), (259, 257 * 65536));
    assert_eq!(proc.memory.get_brk(), 259 * 65536);
    proc.main_channel_addr = layout.channel;
    assert_eq!(exec_target::lay_out_host_program(proc, host, limits), Err(Errno::EBUSY));
}

#[test]
fn a_program_the_host_holds_may_be_larger_than_the_io_budget() {
    use crate::process_layout::Limits;
    let limits = Limits { maximum_pages: 300, threads: 1 };
    let mut computer = Computer::new();
    let mut program = wat::parse_str("(module (import \"env\" \"memory\" (memory 18 1024 shared)))").unwrap();
    // An unnamed custom section. The budget charges two bytes for each.
    let padding = wasm_posix_shared::platform_limits::LIVE_IO_BUDGET_BYTES / 2 + 1;
    program.push(0);
    let mut size = padding;
    while size >= 0x80 {
        program.push(size as u8 | 0x80);
        size >>= 7;
    }
    program.push(size as u8);
    program.resize(program.len() + padding, 0);
    computer.host.add_executable(b"/bin/large", 0o755, &program);
    let handle = computer.host.host_open(b"/bin/large", 0, 0).unwrap();
    let (proc, locks) = computer.table.process_and_advisory_locks(computer.pid).unwrap();
    let host = &mut computer.host;
    exec_target::attach_exe_host_handle(proc, locks, host, handle, b"large").unwrap();
    assert!(exec_target::lay_out_host_program(proc, host, limits).is_ok());
}

#[test]
fn a_large_program_of_the_host_is_not_read_as_a_whole() {
    use crate::process_layout::Limits;
    const LARGE: usize = 24 << 20;
    let mut computer = Computer::new();
    // Data first, because what follows must still be found, and then a custom
    // section as debug information has.
    let mut program = wat::parse_str(format!(
        r#"(module
            (import "env" "memory" (memory 20 16384 shared))
            (global $heap i32 (i32.const 6553600))
            (export "__heap_base" (global $heap))
            (data "{}"))"#, "x".repeat(LARGE)
    )).unwrap();
    let name = b"debug_info";
    let length = 1 + name.len() + LARGE;
    program.push(0);
    program.extend((0..4).map(|index| (length >> (7 * index)) as u8 & 0x7f | if index < 3 { 0x80 } else { 0 }));
    program.push(name.len() as u8);
    program.extend(name);
    program.resize(program.len() + LARGE, 0);
    computer.host.add_executable(b"/bin/large", 0o755, &program);
    let handle = computer.host.host_open(b"/bin/large", 0, 0).unwrap();
    let (proc, locks) = computer.table.process_and_advisory_locks(computer.pid).unwrap();
    exec_target::attach_exe_host_handle(proc, locks, &mut computer.host, handle, b"large").unwrap();
    let _budget = crate::io_buffer::test_budget(1 << 20);
    let limits = Limits { maximum_pages: 300, threads: 1 };
    let layout = exec_target::lay_out_host_program(proc, &mut computer.host, limits).unwrap();
    assert_eq!((layout.pointer_width, layout.initial_pages), (4, 103));
}

#[test]
fn a_script_runs_its_interpreter_with_its_own_name() {
    for (line, expected) in [
        ("/bin/program", &["/bin/program", "/bin/script", "one", "two"][..]),
        ("/bin/program -a b", &["/bin/program", "-a b", "/bin/script", "one", "two"][..]),
    ] {
        let mut computer = Computer::new();
        computer.script("/bin/script", line);
        let token = computer.ask("/bin/script", &["script", "one", "two"]);
        let target = computer.resolve(token).unwrap();
        assert_eq!(computer.entries(token, kind::KIND_ARGV), expected);
        assert_eq!(computer.entries(token, kind::KIND_EXEC_NAME), ["/bin/program"]);
        // The script itself is not held, so its set-ID bits cannot count.
        assert_eq!(computer.held(), ["/bin/program"]);
        computer.commit(target).unwrap();
        assert_eq!(computer.argv(), expected);
    }
    // A caller may give no arguments at all.
    let mut computer = Computer::new();
    computer.script("/bin/script", "/bin/program");
    let token = computer.ask("/bin/script", &[]);
    computer.resolve(token).unwrap();
    assert_eq!(computer.entries(token, kind::KIND_ARGV), ["/bin/program", "/bin/script"]);
}

#[test]
fn what_cannot_run_is_refused_and_leaves_no_file_open() {
    for (path, line, error, reason) in [
        ("/bin/none", None, Errno::ENOENT, false),
        ("/bin/text", None, Errno::ENOEXEC, true),
        ("/bin/script", Some("/bin/none"), Errno::ENOENT, false),
        ("/bin/script", Some("/bin/text"), Errno::ENOEXEC, true),
        ("/bin/script", Some("/bin/second"), Errno::ENOEXEC, true),
    ] {
        let mut computer = Computer::new();
        computer.host.missing_paths.insert(b"/bin/none".to_vec());
        computer.script("/bin/second", "/bin/program");
        if let Some(line) = line {
            computer.script(path, line);
        }
        let token = computer.ask(path, &["x"]);
        assert_eq!(computer.resolve(token), Err(error), "{path} {line:?}");
        assert_eq!(!computer.entries(token, kind::KIND_EXEC_REFUSAL).is_empty(), reason);
        assert!(computer.held().is_empty(), "{path} {line:?}");
        computer.table.end_exec_request(&mut computer.host, computer.pid, token).unwrap();
        computer.assert_nothing_left();
    }
}

#[test]
fn a_script_cannot_push_the_arguments_over_the_limit() {
    let mut computer = Computer::new();
    computer.script("/bin/script", "/bin/program");
    // `A=1`, and what the lists take. One argument is replaced by two.
    let rest = platform_limits::ARG_MAX_BYTES - 8 - 8 - 2 * 5;
    let long = "y".repeat(rest - "s".len());
    let token = computer.ask("/bin/program", &["s", &long]);
    computer.resolve(token).unwrap();
    let token = computer.ask("/bin/script", &["s", &long]);
    assert_eq!(computer.resolve(token), Err(Errno::E2BIG));
}

#[test]
fn the_arguments_must_fit_with_the_pointers_of_the_program_itself() {
    let mut computer = Computer::new();
    assert_eq!(computer.table.get(computer.pid).unwrap().pointer_width, 4);
    let program = wat::parse_str(format!(
        r#"(module (import "env" "memory" (memory i64 1))
            (func (export "__abi_version") (result i32) i32.const {ABI_VERSION}))"#
    ))
    .unwrap();
    computer.host.add_executable(b"/bin/program64", 0o755, &program);
    // `A=1`, the arguments, and what they take up at 4 bytes a pointer.
    let count = 4096;
    let argument = "x".repeat((platform_limits::ARG_MAX_BYTES - 8 - 8) / count - 5);
    let argv = vec![argument.as_str(); count];
    let token = computer.ask("/bin/program", &argv);
    computer.resolve(token).unwrap();
    let token = computer.ask("/bin/program64", &argv);
    assert_eq!(computer.resolve(token), Err(Errno::E2BIG));
    assert_eq!(computer.held(), ["/bin/program"]);
    let token = computer.ask("/bin/program64", &argv[1..count / 2]);
    computer.resolve(token).unwrap();
}

#[test]
fn a_file_that_is_still_arriving_is_read_on_from_where_it_stopped() {
    let mut computer = Computer::new();
    computer.script("/bin/script", "/bin/program");
    computer.host.pread_reported = None;
    let token = computer.ask("/bin/script", &["script"]);
    computer.host.pread_error = Some(Errno::EAGAIN);
    assert_eq!(computer.resolve(token), Err(Errno::EAGAIN));
    assert_eq!(computer.resolve(token), Err(Errno::EAGAIN));
    assert_eq!(computer.held(), ["/bin/script"]);
    computer.host.pread_error = None;
    let target = computer.resolve(token).unwrap();
    assert_eq!(computer.entries(token, kind::KIND_ARGV), ["/bin/program", "/bin/script"]);
    computer.commit(target).unwrap();
    computer.assert_nothing_left();
}

#[test]
fn a_failed_read_ends_the_search() {
    let mut computer = Computer::new();
    let token = computer.ask("/bin/program", &["x"]);
    computer.host.pread_error = Some(Errno::EIO);
    assert_eq!(computer.resolve(token), Err(Errno::EIO));
    assert!(computer.held().is_empty());
    // A file that is shorter than it said.
    computer.host.pread_error = None;
    computer.host.pread_reported = Some(0);
    assert_eq!(computer.resolve(token), Err(Errno::EIO));
    assert!(computer.held().is_empty());
}

#[test]
fn a_request_ends_with_its_target() {
    let mut computer = Computer::new();
    let token = computer.ask("/bin/program", &["x"]);
    let target = computer.resolve(token).unwrap();
    let (proc, locks) = computer.table.process_and_advisory_locks(computer.pid).unwrap();
    exec_target::cancel(proc, locks, &mut computer.host, computer.pid, target).unwrap();
    computer.assert_nothing_left();
    assert_eq!(computer.resolve(token), Err(Errno::EINVAL));
}

#[test]
fn a_committed_exec_ends_the_requests_of_the_other_threads() {
    let mut computer = Computer::new();
    let one = computer.ask("/bin/program", &["one"]);
    let other = computer.ask("/bin/program", &["other"]);
    let target = computer.resolve(one).unwrap();
    computer.resolve(other).unwrap();
    computer.commit(target).unwrap();
    assert_eq!(computer.argv(), ["one"]);
    computer.assert_nothing_left();
    assert_eq!(computer.resolve(other), Err(Errno::EINVAL));
}

#[test]
fn a_thread_that_is_gone_starts_nothing() {
    let mut computer = Computer::new();
    let token = computer.ask("/bin/program", &["x"]);
    let proc = computer.table.get_mut(computer.pid).unwrap();
    let owner = process_owner(proc, proc.pid + 1);
    proc.exec_requests.get_mut(token).unwrap().owner = owner;
    assert_eq!(computer.resolve(token), Err(Errno::ESRCH));
    assert!(computer.held().is_empty());
}

#[test]
fn a_spawned_child_starts_what_its_own_directory_names() {
    let mut computer = Computer::new();
    computer.host.add_executable(b"/there/run", 0o755, b"#!/bin/program\n");
    let parent = computer.pid;
    let child = computer
        .table
        .spawn_child_for_caller(
            parent, parent, &[b"run", b"x"], &[b"B=2"],
            &[crate::spawn::FileAction::Chdir { path: b"/there".to_vec() }],
            &crate::spawn::SpawnAttrs::empty(), &mut computer.host,
        )
        .unwrap();
    let token = computer.table.request_spawn_program(parent, child, b"run").unwrap();
    computer.pid = child;
    let target = computer.resolve(token).unwrap();
    assert_eq!(computer.entries(token, kind::KIND_ARGV), ["/bin/program", "run", "x"]);
    let (proc, locks) = computer.table.process_and_advisory_locks(child).unwrap();
    exec_target::commit_spawn(proc, locks, &mut computer.host, parent, child, target).unwrap();
    assert_eq!(computer.argv(), ["/bin/program", "run", "x"]);
    computer.assert_nothing_left();
}

#[test]
fn an_image_is_read_like_a_program_and_given_up_when_it_fails() {
    let mut computer = Computer::new();
    computer.host.add_executable(b"/lib/image", 0o644 | 0o111, b"image bytes");
    computer.host.missing_paths.insert(b"/lib/none".to_vec());
    let token = computer.ask("/bin/program", &["x"]);
    let target = computer.resolve(token).unwrap();
    let mut image = |computer: &mut Computer, path: &[u8]| {
        computer.table.resolve_exec_image(&mut computer.host, computer.pid, token, path)
    };
    assert_eq!(image(&mut computer, b"/lib/none"), Err(Errno::ENOENT));
    computer.host.pread_error = Some(Errno::EAGAIN);
    assert_eq!(image(&mut computer, b"/lib/image"), Err(Errno::EAGAIN));
    assert_eq!(computer.held(), ["/bin/program", "/lib/image"]);
    computer.host.pread_error = Some(Errno::ENOMEM);
    assert_eq!(image(&mut computer, b"/lib/image"), Err(Errno::ENOMEM));
    assert_eq!(computer.held(), ["/bin/program"]);
    computer.host.pread_error = None;
    let found = image(&mut computer, b"/lib/image").unwrap();
    let proc = computer.table.get(computer.pid).unwrap();
    assert_eq!(exec_target::artifact_bytes(proc, computer.pid, found), Ok(&b"image bytes"[..]));
    assert_eq!(computer.resolve(token), Ok(target));
    // An image that is being read ends with its request.
    computer.host.pread_error = Some(Errno::EAGAIN);
    assert_eq!(image(&mut computer, b"/lib/image"), Err(Errno::EAGAIN));
    computer.table.end_exec_request(&mut computer.host, computer.pid, token).unwrap();
    assert_eq!(computer.held(), ["/lib/image"]);
}
