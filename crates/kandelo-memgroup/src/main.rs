//! `kandelo-memgroup`: the calls. See `lib.rs` for the command line.
//!
//! The program asks the kernel through `kandelo.memgroup.v1` and reads the
//! kernel's own views under `/proc/kandelo/memgroups`. It keeps no state and
//! decides nothing: the kernel creates the group, checks permission, and
//! decides at the exec whether the program runs in it.

use kandelo_memgroup::memgroup::*;
use kandelo_memgroup::{
    Attributes, Command, GroupRef, USAGE, VERSION, exec_failure_status, explain_exec_error, explain_group_error,
    format_size, parse,
};
use std::process::ExitCode;

/// The utility's own failures, as `env` and `nsenter` report theirs.
const EXIT_FAILURE: u8 = 125;

#[cfg(target_os = "kandelo")]
#[link(wasm_import_module = "kandelo.memgroup.v1")]
unsafe extern "C" {
    fn __kandelo_memgroup_v1(arg: *mut u8, size: i32, op: i32) -> i32;
}

/// One op with its record. A non-negative result is the op's answer; an
/// error is the positive errno.
fn memgroup<T: Copy>(op: i32, record: &mut T) -> Result<i32, i32> {
    #[cfg(target_os = "kandelo")]
    let result = unsafe {
        __kandelo_memgroup_v1(record as *mut T as *mut u8, size_of::<T>() as i32, op)
    };
    // WHY a native build at all: the command line and messages are tested
    // with ordinary `cargo test`. There is no kernel to ask there.
    #[cfg(not(target_os = "kandelo"))]
    let result = {
        let _ = (op, record);
        -95
    };
    if result < 0 { Err(-result) } else { Ok(result) }
}

fn name_field(name: Option<&str>) -> [u8; MEMGROUP_NAME_BYTES] {
    let mut field = [0u8; MEMGROUP_NAME_BYTES];
    if let Some(name) = name {
        // `parse` already checked the length and alphabet.
        field[..name.len()].copy_from_slice(name.as_bytes());
    }
    field
}

fn create(attributes: &Attributes, join_existing: bool) -> Result<i32, i32> {
    memgroup(MEMGROUP_OP_CREATE, &mut MemgroupCreate {
        memory_bytes: attributes.memory_bytes,
        maximum_processes: attributes.maximum_processes,
        maximum_tasks: attributes.maximum_tasks,
        flags: if attributes.gpu { MEMGROUP_GPU } else { 0 }
            | if attributes.copy_on_write { MEMGROUP_COPY_ON_WRITE } else { 0 },
        mode: attributes.mode,
        // The program that is started must not hold its own group open by
        // accident: the group ends with its last member.
        fd_flags: MEMGROUP_CLOEXEC,
        options: if join_existing { MEMGROUP_JOIN_EXISTING } else { 0 },
        name: name_field(attributes.name.as_deref()),
    })
}

fn open(group: &GroupRef, rights: u32) -> Result<i32, i32> {
    let (id, name) = match group {
        GroupRef::Id(id) => (*id, None),
        GroupRef::Name(name) => (0, Some(name.as_str())),
    };
    memgroup(MEMGROUP_OP_OPEN, &mut MemgroupOpen {
        id,
        rights,
        fd_flags: MEMGROUP_CLOEXEC,
        reserved: 0,
        name: name_field(name),
    })
}

/// Make the group behind `fd` this process's exec memory group and exec the
/// program. Returns only when the exec failed.
fn exec_in_group(fd: i32, program: &[String]) -> ExitCode {
    if let Err(errno) = memgroup(MEMGROUP_OP_SET_EXEC, &mut MemgroupSetExec { fd, reserved: 0 }) {
        eprintln!("kandelo-memgroup: {}", explain_group_error("cannot select the group", errno));
        return ExitCode::from(EXIT_FAILURE);
    }
    use std::os::unix::process::CommandExt;
    let error = std::process::Command::new(&program[0]).args(&program[1..]).exec();
    let errno = error.raw_os_error().unwrap_or(0);
    eprintln!("kandelo-memgroup: {}", explain_exec_error(&program[0], errno));
    ExitCode::from(exec_failure_status(errno))
}

fn read_fields(path: &str) -> Option<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(
        text.lines()
            .filter_map(|line| line.split_once(":\t"))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    )
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields.iter().find(|(name, _)| name == key).map_or("", |(_, value)| value.as_str())
}

fn bytes(fields: &[(String, String)], key: &str) -> String {
    field(fields, key).parse::<u64>().map_or_else(|_| "?".to_string(), format_size)
}

fn list() -> ExitCode {
    const ROOT: &str = "/proc/kandelo/memgroups";
    let Some(machine) = read_fields(&format!("{ROOT}/machine")) else {
        eprintln!("kandelo-memgroup: this machine has no memory groups");
        return ExitCode::from(EXIT_FAILURE);
    };
    println!(
        "machine: {} of {} reserved, {} of {} groups",
        bytes(&machine, "ReservedBytes"),
        bytes(&machine, "TotalBytes"),
        field(&machine, "Groups"),
        field(&machine, "MaxGroups"),
    );
    let mut ids: Vec<u32> = std::fs::read_dir(ROOT)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    ids.sort_unstable();
    if ids.is_empty() {
        return ExitCode::SUCCESS;
    }
    println!("{:>4}  {:<16} {:<8} {:>8} {:>8}  {:<17} {}", "ID", "NAME", "STATE", "MEMORY", "USED", "FLAGS", "PROCESSES");
    for id in ids {
        // A group can end between the listing and the read.
        let Some(status) = read_fields(&format!("{ROOT}/{id}/status")) else { continue };
        // The member list needs the group's read right.
        let members = match std::fs::read_to_string(format!("{ROOT}/{id}/procs")) {
            Ok(text) => text.split_whitespace().collect::<Vec<_>>().join(" "),
            Err(_) => format!("{} (not listed: no read right)", field(&status, "Processes")),
        };
        let name = field(&status, "Name");
        let flags = field(&status, "Flags");
        println!(
            "{:>4}  {:<16} {:<8} {:>8} {:>8}  {:<17} {}",
            id,
            if name.is_empty() { "-" } else { name },
            field(&status, "State"),
            bytes(&status, "MemoryBytes"),
            bytes(&status, "AllocatedBytes"),
            if flags.is_empty() { "-" } else { flags },
            members,
        );
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&args) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("kandelo-memgroup: {error}\nTry 'kandelo-memgroup --help'.");
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    match command {
        Command::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("{VERSION}");
            ExitCode::SUCCESS
        }
        Command::List => list(),
        Command::New { attributes, join_existing, program } => match create(&attributes, join_existing) {
            Ok(fd) => exec_in_group(fd, &program),
            Err(errno) => {
                eprintln!("kandelo-memgroup: {}", explain_group_error("cannot create the group", errno));
                ExitCode::from(EXIT_FAILURE)
            }
        },
        Command::Join { group, program } => match open(&group, MEMGROUP_RIGHT_JOIN) {
            Ok(fd) => exec_in_group(fd, &program),
            Err(errno) => {
                eprintln!("kandelo-memgroup: {}", explain_group_error(&format!("cannot join group {group}"), errno));
                ExitCode::from(EXIT_FAILURE)
            }
        },
        Command::Kill { group } => {
            let killed = open(&group, MEMGROUP_RIGHT_ADMIN)
                .and_then(|fd| memgroup(MEMGROUP_OP_KILL, &mut MemgroupKill { fd, reserved: 0 }));
            match killed {
                Ok(_) => ExitCode::SUCCESS,
                Err(errno) => {
                    eprintln!("kandelo-memgroup: {}", explain_group_error(&format!("cannot stop group {group}"), errno));
                    ExitCode::from(EXIT_FAILURE)
                }
            }
        }
    }
}
