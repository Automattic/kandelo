//! `kandelo-memgroup`: create a memory group or join one, and start a
//! program in it.
//!
//! A memory group is one shared memory that its member processes run in.
//! The kernel creates groups, charges each against the machine's budget and
//! decides who is a member; this program only asks. It works the way
//! `nsenter` and `jexec` do: it selects the group for its own next exec and
//! then execs the program, so the program runs in the same process.
//!
//! This library holds everything that does not need a kernel: the command
//! line, sizes, and the messages. `main.rs` holds the calls.

use std::fmt;

pub use wasm_posix_shared::memgroup;

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// `--new [attributes] -- program [args]`, or with `join_existing`,
    /// `-n NAME --create [attributes] -- program [args]`: join the group
    /// NAME, creating it with these attributes if it does not exist.
    New { attributes: Attributes, join_existing: bool, program: Vec<String> },
    /// `-n NAME -- program [args]` or `--id ID -- program [args]`
    Join { group: GroupRef, program: Vec<String> },
    /// `--list`
    List,
    /// `--kill NAME|ID`
    Kill { group: GroupRef },
    /// `--help`
    Help,
    /// `--version`
    Version,
}

/// A group named on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupRef {
    Name(String),
    Id(u32),
}

impl fmt::Display for GroupRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GroupRef::Name(name) => write!(f, "{name}"),
            GroupRef::Id(id) => write!(f, "{id}"),
        }
    }
}

/// The creation attributes `--new` takes. They are fixed for the group's
/// life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attributes {
    pub name: Option<String>,
    pub memory_bytes: u64,
    pub maximum_processes: u32,
    pub maximum_tasks: u32,
    pub mode: u32,
    pub gpu: bool,
    pub copy_on_write: bool,
}

impl Default for Attributes {
    fn default() -> Self {
        Self {
            name: None,
            memory_bytes: memgroup::MEMGROUP_DEFAULT_MEMORY_BYTES,
            maximum_processes: 0,
            maximum_tasks: 0,
            mode: 0o700,
            gpu: false,
            copy_on_write: false,
        }
    }
}

/// A command line this program cannot act on.
#[derive(Debug, PartialEq, Eq)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `kandelo-memgroup --help`. The page `man kandelo-memgroup` shows is laid
/// out from it: the usage lines, then the one-line summary the page's NAME
/// line takes, then the description and the options.
pub const USAGE: &str = "\
Usage: kandelo-memgroup --new [OPTION]... -- PROGRAM [ARG]...
  or:  kandelo-memgroup --name NAME [--create [OPTION]...] -- PROGRAM [ARG]...
  or:  kandelo-memgroup --id ID -- PROGRAM [ARG]...
  or:  kandelo-memgroup --list
  or:  kandelo-memgroup --kill NAME|ID

Start a program in a memory group.

A memory group is one shared memory that its member processes run in.
Members can read and write each other's memory. The user who creates a
group owns it, and --mode says who else may join it.

  --new            create a group for PROGRAM; it ends with its last member
  -n, --name NAME  with --new, name the group; alone, join the group NAME
  --create         with --name, join the group NAME, or create it with the
                   attributes given here if it does not exist
  --id ID          join the group with this id

A new group (--new, or --create when the group does not exist) takes:

  --memory SIZE    the new group's memory budget (default 64M); a number of
                   bytes, or a number with K, M or G (powers of 1024)
  --processes N    most member processes at once (default: no quota)
  --tasks N        most member threads at once (default: no quota)
  --mode MODE      who may join, read and stop the group, as octal
                   permission bits (default 700: the owner only)
  --gpu            the machine's GPU serves this group (one group at a time)
  --copy-on-write  fork shares memory pages until one side writes them,
                   instead of copying them (default: fork copies)

Without a program:

  --list           list the machine's groups and their members
  --kill NAME|ID   stop a group: no new members, and SIGKILL to each member
  -h, --help       display this help and exit
  --version        output version information and exit

PROGRAM and the programs it starts stay in the group while they have a build
for memory groups. A program that has none runs as an ordinary process,
outside the group. Asking to start such a program in a group is an error.

Exit status is that of PROGRAM, or 125 if kandelo-memgroup itself fails,
126 if PROGRAM cannot start in the group, and 127 if it is not found.
";

/// The first line of `kandelo-memgroup --version`: the command, its package
/// and that package's version.
pub const VERSION: &str = concat!("kandelo-memgroup (Kandelo kandelo-memgroup) ", env!("CARGO_PKG_VERSION"));

/// Parse a size: a number of bytes, or a number with a `K`, `M` or `G`
/// suffix (powers of 1024), optionally followed by `iB` or `B`.
pub fn parse_size(text: &str) -> Result<u64, UsageError> {
    let invalid = || UsageError(format!("invalid size '{text}': use bytes, or a number with K, M or G"));
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &text[digits.len()..];
    let value: u64 = digits.parse().map_err(|_| invalid())?;
    let shift = match suffix.to_ascii_uppercase().as_str() {
        "" | "B" => 0,
        "K" | "KB" | "KIB" => 10,
        "M" | "MB" | "MIB" => 20,
        "G" | "GB" | "GIB" => 30,
        _ => return Err(invalid()),
    };
    value.checked_shl(shift).filter(|bytes| bytes >> shift == value).ok_or_else(invalid)
}

/// A size as the shortest exact form `parse_size` accepts.
pub fn format_size(bytes: u64) -> String {
    for (shift, suffix) in [(30, "G"), (20, "M"), (10, "K")] {
        if bytes != 0 && bytes % (1u64 << shift) == 0 {
            return format!("{}{suffix}", bytes >> shift);
        }
    }
    bytes.to_string()
}

fn parse_group(text: &str) -> GroupRef {
    match text.parse::<u32>() {
        Ok(id) if id != 0 => GroupRef::Id(id),
        _ => GroupRef::Name(text.to_string()),
    }
}

fn check_name(name: &str) -> Result<(), UsageError> {
    if memgroup::valid_name(name.as_bytes()) {
        Ok(())
    } else {
        Err(UsageError(format!(
            "invalid group name '{name}': use 1 to {} of A-Z a-z 0-9 . _ -, not starting with . or -, and not only digits",
            memgroup::MEMGROUP_NAME_MAX
        )))
    }
}

/// Parse the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Command, UsageError> {
    let mut new = false;
    let mut create = false;
    let mut list = false;
    let mut kill: Option<GroupRef> = None;
    let mut id: Option<u32> = None;
    let mut attributes = Attributes::default();
    let mut attribute_given: Option<&str> = None;
    let mut program: Option<Vec<String>> = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        index += 1;
        // `--option=value` and `--option value` are the same.
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
            _ => (arg, None),
        };
        let mut value = |name: &str| -> Result<String, UsageError> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            let value = args.get(index).cloned().ok_or_else(|| UsageError(format!("{name} needs a value")))?;
            index += 1;
            Ok(value)
        };
        let number = |name: &str, text: String| -> Result<u32, UsageError> {
            text.parse::<u32>().map_err(|_| UsageError(format!("{name} needs a whole number, not '{text}'")))
        };
        match flag {
            "--" => {
                program = Some(args[index..].to_vec());
                break;
            }
            "-h" | "--help" => return Ok(Command::Help),
            "--version" => return Ok(Command::Version),
            "--new" => new = true,
            "--create" => create = true,
            "--list" => list = true,
            "--kill" => kill = Some(parse_group(&value("--kill")?)),
            "-n" | "--name" => {
                let name = value("--name")?;
                check_name(&name)?;
                attributes.name = Some(name);
            }
            "--id" => {
                let text = value("--id")?;
                id = Some(number("--id", text)?).filter(|id| *id != 0);
                if id.is_none() {
                    return Err(UsageError("--id needs a group id, which is never 0".into()));
                }
            }
            "--memory" => {
                attributes.memory_bytes = parse_size(&value("--memory")?)?;
                if attributes.memory_bytes == 0 {
                    return Err(UsageError("--memory needs a size greater than 0".into()));
                }
                attribute_given = Some("--memory");
            }
            "--processes" => {
                let text = value("--processes")?;
                attributes.maximum_processes = number("--processes", text)?;
                attribute_given = Some("--processes");
            }
            "--tasks" => {
                let text = value("--tasks")?;
                attributes.maximum_tasks = number("--tasks", text)?;
                attribute_given = Some("--tasks");
            }
            "--mode" => {
                let text = value("--mode")?;
                attributes.mode = u32::from_str_radix(&text, 8)
                    .ok()
                    .filter(|mode| mode & !0o777 == 0)
                    .ok_or_else(|| UsageError(format!("--mode needs octal permission bits such as 700 or 750, not '{text}'")))?;
                attribute_given = Some("--mode");
            }
            "--gpu" => {
                attributes.gpu = true;
                attribute_given = Some("--gpu");
            }
            "--copy-on-write" => {
                attributes.copy_on_write = true;
                attribute_given = Some("--copy-on-write");
            }
            other if other.starts_with('-') => {
                return Err(UsageError(format!("unknown option '{other}'")));
            }
            other => {
                return Err(UsageError(format!(
                    "unexpected argument '{other}': put -- before the program to start"
                )));
            }
        }
    }

    if list || kill.is_some() {
        if new || create || program.is_some() || id.is_some() || attributes.name.is_some() || attribute_given.is_some() || (list && kill.is_some()) {
            return Err(UsageError("--list and --kill take no other options".into()));
        }
        return Ok(match kill {
            Some(group) => Command::Kill { group },
            None => Command::List,
        });
    }

    let program = match program {
        Some(program) if !program.is_empty() => program,
        _ => return Err(UsageError("no program to start: end the options with -- PROGRAM [ARG...]".into())),
    };
    if new && create {
        return Err(UsageError("--new always creates a group and --create joins one that exists; use one of them".into()));
    }
    if new || create {
        if id.is_some() {
            return Err(UsageError("--id joins an existing group and cannot be used with --new or --create".into()));
        }
        if create && attributes.name.is_none() {
            return Err(UsageError("--create needs --name NAME: the group to join, or to create if it does not exist".into()));
        }
        return Ok(Command::New { attributes, join_existing: create, program });
    }
    // Attributes are fixed when a group is created; a join cannot set them.
    if let Some(option) = attribute_given {
        return Err(UsageError(format!("{option} sets a new group's attributes; use it with --new or --create")));
    }
    let group = match (attributes.name, id) {
        (Some(_), Some(_)) => return Err(UsageError("name the group with --name or --id, not both".into())),
        (Some(name), None) => GroupRef::Name(name),
        (None, Some(id)) => GroupRef::Id(id),
        (None, None) => {
            return Err(UsageError("say which group: --new creates one, --name NAME or --id ID joins one".into()));
        }
    };
    Ok(Command::Join { group, program })
}

/// What a kernel refusal means for the person at the terminal. `errno` is
/// the positive errno the kernel answered.
pub fn explain_group_error(operation: &str, errno: i32) -> String {
    let reason = match errno {
        1 => "permission denied",
        2 => "no such group",
        11 => "the group is at its process or task quota",
        12 => "the machine does not have that much group memory free, or already has its limit of groups; see --list",
        13 => "permission denied: the group's mode does not let you do that",
        16 => "the group is stopping and takes no new members, or another group already has the GPU",
        17 => "a group with that name already exists; join it with --name, or choose another name",
        22 => "the kernel refused these attributes; a group needs at least 128K and at most 4G of memory",
        24 => "too many open files",
        38 | 95 => "this machine has no memory groups",
        _ => return format!("{operation}: error {errno}"),
    };
    format!("{operation}: {reason}")
}

/// What a failed exec means, in the same terms.
pub fn explain_exec_error(program: &str, errno: i32) -> String {
    match errno {
        2 => format!("{program}: no such program"),
        8 => format!(
            "{program}: this program has no build for memory groups, so it cannot run in one. \
             Its package must declare a shared_memory_from output."
        ),
        11 => format!("{program}: the group is at its process or task quota"),
        12 => format!("{program}: not enough memory in the group or on the machine to start it"),
        13 => format!("{program}: permission denied"),
        16 => format!("{program}: the group is stopping and takes no new members"),
        _ => format!("{program}: cannot start: error {errno}"),
    }
}

/// The exit status for a failed exec: 127 when the program was not found and
/// 126 when it was found but could not be started, as `env` and `nsenter`
/// report it.
pub fn exec_failure_status(errno: i32) -> u8 {
    if errno == 2 { 127 } else { 126 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn sizes_are_bytes_with_binary_suffixes() {
        assert_eq!(parse_size("65536"), Ok(65536));
        assert_eq!(parse_size("128K"), Ok(128 << 10));
        assert_eq!(parse_size("64M"), Ok(64 << 20));
        assert_eq!(parse_size("2g"), Ok(2 << 30));
        assert_eq!(parse_size("1MiB"), Ok(1 << 20));
        assert_eq!(parse_size("1KB"), Ok(1024));
        for bad in ["", "M", "1.5G", "-1", "12T", "1 M", "99999999999999999999", "17179869184G"] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
        assert_eq!(format_size(64 << 20), "64M");
        assert_eq!(format_size(1 << 30), "1G");
        assert_eq!(format_size(131072), "128K");
        assert_eq!(format_size(1000), "1000");
        assert_eq!(format_size(0), "0");
    }

    #[test]
    fn new_takes_attributes_and_a_program() {
        assert_eq!(
            parse(&args(&["--new", "--", "sway"])),
            Ok(Command::New { attributes: Attributes::default(), join_existing: false, program: args(&["sway"]) }),
        );
        let parsed = parse(&args(&[
            "--new", "--name", "build", "--memory=128M", "--processes", "8", "--tasks", "32", "--mode", "750", "--gpu",
            "--copy-on-write", "--", "make", "-j4",
        ]));
        assert_eq!(parsed, Ok(Command::New {
            attributes: Attributes {
                name: Some("build".into()),
                memory_bytes: 128 << 20,
                maximum_processes: 8,
                maximum_tasks: 32,
                mode: 0o750,
                gpu: true,
                copy_on_write: true,
            },
            join_existing: false,
            program: args(&["make", "-j4"]),
        }));
        // Everything after -- belongs to the program, options included.
        assert_eq!(
            parse(&args(&["--new", "--", "prog", "--new", "--list"])),
            Ok(Command::New { attributes: Attributes::default(), join_existing: false, program: args(&["prog", "--new", "--list"]) }),
        );
        // --create joins NAME, or creates it with these attributes.
        assert_eq!(
            parse(&args(&["-n", "display", "--create", "--memory", "512M", "--gpu", "--", "sway"])),
            Ok(Command::New {
                attributes: Attributes { name: Some("display".into()), memory_bytes: 512 << 20, gpu: true, ..Attributes::default() },
                join_existing: true,
                program: args(&["sway"]),
            }),
        );
        assert!(parse(&args(&["--create", "--", "sway"])).is_err());
        assert!(parse(&args(&["--new", "--create", "-n", "x", "--", "sway"])).is_err());
    }

    #[test]
    fn a_join_names_one_existing_group_and_sets_no_attributes() {
        assert_eq!(
            parse(&args(&["-n", "desktop", "--", "foot"])),
            Ok(Command::Join { group: GroupRef::Name("desktop".into()), program: args(&["foot"]) }),
        );
        assert_eq!(
            parse(&args(&["--id", "3", "--", "foot"])),
            Ok(Command::Join { group: GroupRef::Id(3), program: args(&["foot"]) }),
        );
        for bad in [
            &["-n", "desktop", "--memory", "1G", "--", "foot"][..],
            &["-n", "desktop", "--gpu", "--", "foot"],
            &["-n", "desktop", "--id", "3", "--", "foot"],
            &["--id", "0", "--", "foot"],
            &["--", "foot"],
            &["-n", "desktop"],
            &["-n", "desktop", "--"],
            &["--new", "--id", "3", "--", "foot"],
            &["-n", "12", "--", "foot"],
            &["-n", "a b", "--", "foot"],
            &["--new", "foot"],
            &["--new", "--mode", "888", "--", "foot"],
            &["--new", "--mode", "1700", "--", "foot"],
            &["--new", "--memory", "0", "--", "foot"],
            &["--new", "--frobnicate", "--", "foot"],
            &["--new", "--memory"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    /// `kandelo-memgroup-docs` lays the manual page out from this text: the
    /// usage paragraph, then a paragraph of exactly one line for NAME.
    #[test]
    fn help_has_a_usage_paragraph_and_a_one_line_summary() {
        let mut paragraphs = USAGE.split("\n\n");
        let usage = paragraphs.next().unwrap();
        assert!(usage.starts_with("Usage: kandelo-memgroup "));
        // help2man reads the synopsis from the usage line and the "or:"
        // lines after it; a wrapped line would end it early.
        assert!(usage.lines().skip(1).all(|line| line.starts_with("  or:  kandelo-memgroup ")));
        assert_eq!(paragraphs.next(), Some("Start a program in a memory group."));
        assert!(USAGE.lines().all(|line| line.len() <= 80), "a help line is wider than a terminal");
        assert_eq!(VERSION, "kandelo-memgroup (Kandelo kandelo-memgroup) 0.1.0");
    }

    #[test]
    fn list_kill_and_help_stand_alone() {
        assert_eq!(parse(&args(&["--list"])), Ok(Command::List));
        assert_eq!(parse(&args(&["--kill", "desktop"])), Ok(Command::Kill { group: GroupRef::Name("desktop".into()) }));
        assert_eq!(parse(&args(&["--kill=7"])), Ok(Command::Kill { group: GroupRef::Id(7) }));
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["--new", "-h", "--", "x"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
        // After `--` every word is the program's.
        assert!(matches!(parse(&args(&["--new", "--", "x", "--version"])), Ok(Command::New { .. })));
        assert!(parse(&args(&["--list", "--new", "--", "x"])).is_err());
        assert!(parse(&args(&["--list", "--kill", "x"])).is_err());
        assert!(parse(&args(&["--kill", "x", "-n", "y"])).is_err());
        assert!(parse(&args(&[])).is_err());
    }

    #[test]
    fn refusals_say_what_to_do() {
        assert!(explain_exec_error("ls", 8).contains("no build for memory groups"));
        assert!(explain_exec_error("ls", 2).contains("no such program"));
        assert_eq!((exec_failure_status(2), exec_failure_status(8)), (127, 126));
        assert!(explain_group_error("create", 17).contains("already exists"));
        assert!(explain_group_error("create", 12).contains("--list"));
        assert_eq!(explain_group_error("open desktop", 2), "open desktop: no such group");
        assert_eq!(explain_group_error("create", 77), "create: error 77");
    }
}
