use super::super::{ExecRequest, process_owner};
use super::*;
use crate::process::ProcessStrings;
use crate::syscalls::tests::MockHostIO;
use alloc::{format, vec, vec::Vec};
use wasm_posix_shared::flags::AT_FDCWD;
use wasm_posix_shared::{ABI_VERSION, platform_limits, process_metadata_contract as kind};

struct Machine {
    table: ProcessTable,
    host: MockHostIO,
    pid: u32,
}

impl Machine {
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
    let mut machine = Machine::new();
    let token = machine.ask("/bin/program", &["program", "x"]);
    let target = machine.resolve(token).unwrap();
    // Asking again gives the same answer and opens nothing.
    assert_eq!(machine.resolve(token), Ok(target));
    assert_eq!(machine.held(), ["/bin/program"]);
    assert!(machine.argv().is_empty());
    machine.commit(target).unwrap();
    assert_eq!(machine.argv(), ["program", "x"]);
    assert_eq!(machine.table.get(machine.pid).unwrap().environ.len(), 1);
    machine.assert_nothing_left();
}

#[test]
fn a_script_runs_its_interpreter_with_its_own_name() {
    for (line, expected) in [
        ("/bin/program", &["/bin/program", "/bin/script", "one", "two"][..]),
        ("/bin/program -a b", &["/bin/program", "-a b", "/bin/script", "one", "two"][..]),
    ] {
        let mut machine = Machine::new();
        machine.script("/bin/script", line);
        let token = machine.ask("/bin/script", &["script", "one", "two"]);
        let target = machine.resolve(token).unwrap();
        assert_eq!(machine.entries(token, kind::KIND_ARGV), expected);
        assert_eq!(machine.entries(token, kind::KIND_EXEC_NAME), ["/bin/program"]);
        // The script itself is not held, so its set-ID bits cannot count.
        assert_eq!(machine.held(), ["/bin/program"]);
        machine.commit(target).unwrap();
        assert_eq!(machine.argv(), expected);
    }
    // A caller may give no arguments at all.
    let mut machine = Machine::new();
    machine.script("/bin/script", "/bin/program");
    let token = machine.ask("/bin/script", &[]);
    machine.resolve(token).unwrap();
    assert_eq!(machine.entries(token, kind::KIND_ARGV), ["/bin/program", "/bin/script"]);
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
        let mut machine = Machine::new();
        machine.host.missing_paths.insert(b"/bin/none".to_vec());
        machine.script("/bin/second", "/bin/program");
        if let Some(line) = line {
            machine.script(path, line);
        }
        let token = machine.ask(path, &["x"]);
        assert_eq!(machine.resolve(token), Err(error), "{path} {line:?}");
        assert_eq!(!machine.entries(token, kind::KIND_EXEC_REFUSAL).is_empty(), reason);
        assert!(machine.held().is_empty(), "{path} {line:?}");
        machine.table.end_exec_request(&mut machine.host, machine.pid, token).unwrap();
        machine.assert_nothing_left();
    }
}

#[test]
fn a_script_cannot_push_the_arguments_over_a_limit() {
    let mut machine = Machine::new();
    machine.script("/bin/script", "/bin/program");
    // One argument is replaced by two.
    let most = vec!["x"; platform_limits::PROCESS_STARTUP_MAX_ARGV_COUNT];
    let token = machine.ask("/bin/script", &most[1..]);
    machine.resolve(token).unwrap();
    let token = machine.ask("/bin/script", &most);
    assert_eq!(machine.resolve(token), Err(Errno::E2BIG));

    // Just under ARG_MAX, until the interpreter's name is added.
    let long = "y".repeat(platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES);
    let full = platform_limits::ARG_MAX_BYTES / (long.len() + 5);
    let mut argv = vec![long.as_str(); full];
    let rest = platform_limits::ARG_MAX_BYTES - 8 - 8 - full * (long.len() + 5) - 5;
    argv.push(&long[..rest]);
    let token = machine.ask("/bin/program", &argv);
    machine.resolve(token).unwrap();
    argv[0] = "s";
    argv.push(&long[..long.len() - 20]);
    let token = machine.ask("/bin/script", &argv);
    assert_eq!(machine.resolve(token), Err(Errno::E2BIG));
}

#[test]
fn a_file_that_is_still_arriving_is_read_on_from_where_it_stopped() {
    let mut machine = Machine::new();
    machine.script("/bin/script", "/bin/program");
    machine.host.pread_reported = None;
    let token = machine.ask("/bin/script", &["script"]);
    machine.host.pread_error = Some(Errno::EAGAIN);
    assert_eq!(machine.resolve(token), Err(Errno::EAGAIN));
    assert_eq!(machine.resolve(token), Err(Errno::EAGAIN));
    assert_eq!(machine.held(), ["/bin/script"]);
    machine.host.pread_error = None;
    let target = machine.resolve(token).unwrap();
    assert_eq!(machine.entries(token, kind::KIND_ARGV), ["/bin/program", "/bin/script"]);
    machine.commit(target).unwrap();
    machine.assert_nothing_left();
}

#[test]
fn a_failed_read_ends_the_search() {
    let mut machine = Machine::new();
    let token = machine.ask("/bin/program", &["x"]);
    machine.host.pread_error = Some(Errno::EIO);
    assert_eq!(machine.resolve(token), Err(Errno::EIO));
    assert!(machine.held().is_empty());
    // A file that is shorter than it said.
    machine.host.pread_error = None;
    machine.host.pread_reported = Some(0);
    assert_eq!(machine.resolve(token), Err(Errno::EIO));
    assert!(machine.held().is_empty());
}

#[test]
fn a_request_ends_with_its_target() {
    let mut machine = Machine::new();
    let token = machine.ask("/bin/program", &["x"]);
    let target = machine.resolve(token).unwrap();
    let (proc, locks) = machine.table.process_and_advisory_locks(machine.pid).unwrap();
    exec_target::cancel(proc, locks, &mut machine.host, machine.pid, target).unwrap();
    machine.assert_nothing_left();
    assert_eq!(machine.resolve(token), Err(Errno::EINVAL));
}

#[test]
fn a_committed_exec_ends_the_requests_of_the_other_threads() {
    let mut machine = Machine::new();
    let one = machine.ask("/bin/program", &["one"]);
    let other = machine.ask("/bin/program", &["other"]);
    let target = machine.resolve(one).unwrap();
    machine.resolve(other).unwrap();
    machine.commit(target).unwrap();
    assert_eq!(machine.argv(), ["one"]);
    machine.assert_nothing_left();
    assert_eq!(machine.resolve(other), Err(Errno::EINVAL));
}

#[test]
fn a_thread_that_is_gone_starts_nothing() {
    let mut machine = Machine::new();
    let token = machine.ask("/bin/program", &["x"]);
    let proc = machine.table.get_mut(machine.pid).unwrap();
    let owner = process_owner(proc, proc.pid + 1);
    proc.exec_requests.get_mut(token).unwrap().owner = owner;
    assert_eq!(machine.resolve(token), Err(Errno::ESRCH));
    assert!(machine.held().is_empty());
}

#[test]
fn a_spawned_child_starts_what_its_own_directory_names() {
    let mut machine = Machine::new();
    machine.host.add_executable(b"/there/run", 0o755, b"#!/bin/program\n");
    let parent = machine.pid;
    let child = machine
        .table
        .spawn_child_for_caller(
            parent, parent, &[b"run", b"x"], &[b"B=2"],
            &[crate::spawn::FileAction::Chdir { path: b"/there".to_vec() }],
            &crate::spawn::SpawnAttrs::empty(), &mut machine.host,
        )
        .unwrap();
    machine.table.request_spawn_program(parent, child, b"run").unwrap();
    let requests = &machine.table.get(child).unwrap().exec_requests;
    assert_eq!(requests.of_spawn(parent + 9), Err(Errno::EINVAL));
    let token = requests.of_spawn(parent).unwrap();
    machine.pid = child;
    let target = machine.resolve(token).unwrap();
    assert_eq!(machine.entries(token, kind::KIND_ARGV), ["/bin/program", "/there/run", "x"]);
    let (proc, locks) = machine.table.process_and_advisory_locks(child).unwrap();
    exec_target::commit_spawn(proc, locks, &mut machine.host, parent, child, target).unwrap();
    assert_eq!(machine.argv(), ["/bin/program", "/there/run", "x"]);
    machine.assert_nothing_left();
}

#[test]
fn an_image_is_read_like_a_program_and_given_up_when_it_fails() {
    let mut machine = Machine::new();
    machine.host.add_executable(b"/lib/image", 0o644 | 0o111, b"image bytes");
    machine.host.missing_paths.insert(b"/lib/none".to_vec());
    let token = machine.ask("/bin/program", &["x"]);
    let target = machine.resolve(token).unwrap();
    let mut image = |machine: &mut Machine, path: &[u8]| {
        machine.table.resolve_exec_image(&mut machine.host, machine.pid, token, path)
    };
    assert_eq!(image(&mut machine, b"/lib/none"), Err(Errno::ENOENT));
    machine.host.pread_error = Some(Errno::EAGAIN);
    assert_eq!(image(&mut machine, b"/lib/image"), Err(Errno::EAGAIN));
    assert_eq!(machine.held(), ["/bin/program", "/lib/image"]);
    machine.host.pread_error = Some(Errno::ENOMEM);
    assert_eq!(image(&mut machine, b"/lib/image"), Err(Errno::ENOMEM));
    assert_eq!(machine.held(), ["/bin/program"]);
    machine.host.pread_error = None;
    let found = image(&mut machine, b"/lib/image").unwrap();
    let proc = machine.table.get(machine.pid).unwrap();
    assert_eq!(exec_target::artifact_bytes(proc, machine.pid, found), Ok(&b"image bytes"[..]));
    assert_eq!(machine.resolve(token), Ok(target));
    // An image that is being read ends with its request.
    machine.host.pread_error = Some(Errno::EAGAIN);
    assert_eq!(image(&mut machine, b"/lib/image"), Err(Errno::EAGAIN));
    machine.table.end_exec_request(&mut machine.host, machine.pid, token).unwrap();
    assert_eq!(machine.held(), ["/lib/image"]);
}
