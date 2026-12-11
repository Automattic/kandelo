//! Confining the native SDK tool to the files a guest tool could reach.
//!
//! The path translation in `mapping` decides which files a delegated
//! command names, but a compiler also opens files its arguments do not
//! name: `#include` and `#embed` of an absolute path, and whatever a
//! symbolic link on a mount points at when it is followed after the command
//! was checked. Without confinement those would be host files the guest
//! could not otherwise read. So the native tool runs under an operating
//! system sandbox that allows exactly this:
//!
//! - reading (and running) the mounts, the native copy of the guest SDK,
//!   clang's own headers, the native toolchain, and the system libraries a
//!   native program needs to start;
//! - writing only the writable mounts and the service's private temporary
//!   directory and SDK glue cache (and `/dev/null`, and `/dev/tty`: the
//!   terminal the supervisor gives the tool, never the operator's);
//! - looking up any path's metadata, which the operating systems do not
//!   confine separately from reading a directory. A guest can learn that a
//!   host path exists, and its size and times, but not what it holds.
//!
//! macOS confines the tool with `sandbox-exec` and a profile generated for
//! the run. Linux uses Landlock (Linux 5.13 or later, enabled in the
//! kernel). Where neither is available, no run is delegated: the guest
//! runs the tool itself, and the refusal says why.

use std::process::Command;

/// What the native tool may touch. Paths are canonical host paths.
#[derive(Default, Debug)]
pub struct Policy {
    /// Directories and files the tool may read and run.
    pub read: Vec<String>,
    /// Directories the tool may create, write and remove files in.
    pub write: Vec<String>,
}

impl Policy {
    /// Add `path` to `list` once, canonicalized. A path that does not exist
    /// needs no rule.
    fn add(list: &mut Vec<String>, path: &str) {
        let Ok(canonical) = std::fs::canonicalize(path) else { return };
        let canonical = canonical.to_string_lossy().into_owned();
        if !list.contains(&canonical) {
            list.push(canonical);
        }
    }

    pub fn allow_read(&mut self, path: &str) {
        Self::add(&mut self.read, path);
    }

    pub fn allow_write(&mut self, path: &str) {
        Self::add(&mut self.write, path);
    }

    /// The system locations every native program reads to start and run.
    pub fn allow_system(&mut self) {
        for path in SYSTEM_READ {
            self.allow_read(path);
        }
    }
}

#[cfg(target_os = "macos")]
const SYSTEM_READ: &[&str] = &[
    "/usr/lib",
    "/usr/share",
    "/System",
    "/Library/Apple",
    "/private/var/db/dyld",
    "/private/var/db/timezone",
    "/private/etc/localtime",
    "/dev/urandom",
    "/dev/random",
    "/nix/store",
];

#[cfg(target_os = "linux")]
const SYSTEM_READ: &[&str] = &[
    "/usr",
    "/lib",
    "/lib32",
    "/lib64",
    "/bin",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
    // Not /proc: a rule there would cover every process's files, and
    // /proc/self resolves to this process, not the tool.
    "/sys/devices/system/cpu",
    "/dev/urandom",
    "/dev/random",
    "/nix/store",
];

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const SYSTEM_READ: &[&str] = &[];

/// A sandbox ready to apply to one command.
pub struct Confinement {
    #[cfg(target_os = "macos")]
    profile: String,
    #[cfg(target_os = "linux")]
    ruleset: std::os::fd::OwnedFd,
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

    /// A string literal in the profile language.
    fn literal(path: &str) -> String {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    }

    fn rules(paths: &[String]) -> String {
        paths
            .iter()
            .map(|path| {
                if std::path::Path::new(path).is_dir() {
                    format!(" (subpath {})", literal(path))
                } else {
                    format!(" (literal {})", literal(path))
                }
            })
            .collect()
    }

    pub fn prepare(policy: &Policy) -> Result<Confinement, String> {
        if !std::path::Path::new(SANDBOX_EXEC).exists() {
            return Err(format!("this build machine has no {SANDBOX_EXEC} to confine the native tool"));
        }
        let mut readable = policy.read.clone();
        readable.extend(policy.write.iter().cloned());
        let profile = format!(
            "(version 1)\n\
             (deny default)\n\
             (allow process-fork)\n\
             (allow process-exec{read})\n\
             (allow signal (target same-sandbox))\n\
             (allow sysctl-read)\n\
             (allow file-read-metadata)\n\
             (allow file-read* (literal \"/\"){read})\n\
             (allow file-write*{write})\n\
             (allow file-read-data file-write-data (literal \"/dev/null\"))\n\
             (allow file-read-data file-write-data file-ioctl (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
            read = rules(&readable),
            write = rules(&policy.write),
        );
        Ok(Confinement { profile })
    }

    /// The command that runs `program` confined.
    pub fn command(confinement: &Confinement, program: &std::path::Path) -> Command {
        let mut command = Command::new(SANDBOX_EXEC);
        command.arg("-p").arg(&confinement.profile).arg(program);
        command
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    const SYS_LANDLOCK_CREATE_RULESET: i64 = 444;
    const SYS_LANDLOCK_ADD_RULE: i64 = 445;
    const SYS_LANDLOCK_RESTRICT_SELF: i64 = 446;
    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
    const LANDLOCK_RULE_PATH_BENEATH: i32 = 1;
    const PR_SET_NO_NEW_PRIVS: i32 = 38;
    const O_PATH: i32 = 0o10000000;
    const O_CLOEXEC: i32 = 0o2000000;

    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const REMOVE_DIR: u64 = 1 << 4;
    const REMOVE_FILE: u64 = 1 << 5;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_SOCK: u64 = 1 << 9;
    const MAKE_FIFO: u64 = 1 << 10;
    const MAKE_BLOCK: u64 = 1 << 11;
    const MAKE_SYM: u64 = 1 << 12;
    /// Landlock ABI 2.
    const REFER: u64 = 1 << 13;
    /// Landlock ABI 3.
    const TRUNCATE: u64 = 1 << 14;
    /// The rights a rule on a file (not a directory) may carry.
    const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        allowed_access: u64,
        parent_fd: i32,
    }

    unsafe extern "C" {
        fn syscall(number: i64, ...) -> i64;
        fn prctl(option: i32, ...) -> i32;
        fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    }

    fn add_rule(ruleset: &OwnedFd, path: &str, rights: u64, abi_rights: u64) -> Result<(), String> {
        let c_path = CString::new(path).map_err(|_| format!("{path} contains NUL"))?;
        // SAFETY: a NUL-terminated path; the descriptor is owned below.
        let fd = unsafe { open(c_path.as_ptr(), O_PATH | O_CLOEXEC) };
        if fd < 0 {
            return Ok(()); // Gone since the policy was built: nothing to allow.
        }
        // SAFETY: `open` returned a new descriptor this function owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut allowed = rights & abi_rights;
        if !std::path::Path::new(path).is_dir() {
            allowed &= FILE_RIGHTS;
        }
        let rule = PathBeneath { allowed_access: allowed, parent_fd: fd.as_raw_fd() };
        // SAFETY: `rule` is a valid landlock_path_beneath_attr for the call.
        let result = unsafe {
            syscall(SYS_LANDLOCK_ADD_RULE, ruleset.as_raw_fd(), LANDLOCK_RULE_PATH_BENEATH, &rule as *const PathBeneath, 0u32)
        };
        if result != 0 {
            return Err(format!("cannot allow {path}: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }

    pub fn prepare(policy: &Policy) -> Result<Confinement, String> {
        // SAFETY: the version query takes no attribute.
        let abi = unsafe {
            syscall(SYS_LANDLOCK_CREATE_RULESET, std::ptr::null::<RulesetAttr>(), 0usize, LANDLOCK_CREATE_RULESET_VERSION)
        };
        if abi < 1 {
            return Err(format!(
                "this build machine cannot confine the native tool: Landlock is unavailable ({}); \
                 it needs Linux 5.13 or later with Landlock enabled",
                std::io::Error::last_os_error()
            ));
        }
        let mut abi_rights = EXECUTE | WRITE_FILE | READ_FILE | READ_DIR | REMOVE_DIR | REMOVE_FILE | MAKE_CHAR
            | MAKE_DIR | MAKE_REG | MAKE_SOCK | MAKE_FIFO | MAKE_BLOCK | MAKE_SYM;
        if abi >= 2 {
            abi_rights |= REFER;
        }
        if abi >= 3 {
            abi_rights |= TRUNCATE;
        }
        let attr = RulesetAttr { handled_access_fs: abi_rights };
        // SAFETY: `attr` is a valid landlock_ruleset_attr of the given size.
        let fd = unsafe {
            syscall(SYS_LANDLOCK_CREATE_RULESET, &attr as *const RulesetAttr, std::mem::size_of::<RulesetAttr>(), 0u32)
        };
        if fd < 0 {
            return Err(format!("cannot create a Landlock ruleset: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: the call returned a new descriptor (close-on-exec).
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        let read = EXECUTE | READ_FILE | READ_DIR;
        let write = read | WRITE_FILE | REMOVE_DIR | REMOVE_FILE | MAKE_DIR | MAKE_REG | MAKE_SYM | REFER | TRUNCATE;
        for path in &policy.read {
            add_rule(&ruleset, path, read, abi_rights)?;
        }
        for path in &policy.write {
            add_rule(&ruleset, path, write, abi_rights)?;
        }
        add_rule(&ruleset, "/dev/null", READ_FILE | WRITE_FILE | TRUNCATE, abi_rights)?;
        // The tool's controlling terminal, when it has one: the supervisor
        // starts it in a session of its own, so this is never the
        // operator's terminal.
        add_rule(&ruleset, "/dev/tty", READ_FILE | WRITE_FILE, abi_rights)?;
        Ok(Confinement { ruleset })
    }

    pub fn command(confinement: &Confinement, program: &std::path::Path) -> Command {
        let mut command = Command::new(program);
        let ruleset = confinement.ruleset.as_raw_fd();
        // SAFETY: prctl and the Landlock syscall are async-signal-safe and
        // touch no memory of the parent.
        unsafe {
            command.pre_exec(move || {
                if prctl(PR_SET_NO_NEW_PRIVS, 1u64, 0u64, 0u64, 0u64) != 0
                    || syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset, 0u32) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::*;

    pub fn prepare(_policy: &Policy) -> Result<Confinement, String> {
        Err("this build machine cannot confine the native tool (only macOS and Linux can)".into())
    }

    pub fn command(_confinement: &Confinement, program: &std::path::Path) -> Command {
        Command::new(program)
    }
}

/// Build the sandbox for `policy`, or say why this machine cannot.
pub fn prepare(policy: &Policy) -> Result<Confinement, String> {
    imp::prepare(policy)
}

/// A command that runs `program` inside the sandbox. The caller adds the
/// arguments, environment and standard streams.
pub fn command(confinement: &Confinement, program: &std::path::Path) -> Command {
    imp::command(confinement, program)
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    /// Run `script` with /bin/sh in a sandbox for `policy`; its exit status.
    fn confined(policy: &Policy, script: &str) -> i32 {
        let confinement = prepare(policy).expect("this machine can confine a tool");
        command(&confinement, std::path::Path::new("/bin/sh"))
            .arg("-c")
            .arg(script)
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    }

    #[test]
    fn the_tool_reaches_only_what_the_policy_allows() {
        let dir = std::env::temp_dir().join(format!("kandelo-cc-sandbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["read", "write", "outside"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("read/input"), "input\n").unwrap();
        std::fs::write(dir.join("outside/secret"), "secret\n").unwrap();
        std::os::unix::fs::symlink(dir.join("outside/secret"), dir.join("write/link")).unwrap();
        let path = |sub: &str| dir.join(sub).to_string_lossy().into_owned();
        let mut policy = Policy::default();
        policy.allow_system();
        policy.allow_read("/bin");
        policy.allow_read(&path("read"));
        policy.allow_write(&path("write"));

        assert_eq!(confined(&policy, &format!("cat {}", path("read/input"))), 0);
        assert_eq!(confined(&policy, &format!("echo out > {}", path("write/new"))), 0);
        assert_eq!(std::fs::read_to_string(dir.join("write/new")).unwrap(), "out\n");
        assert_eq!(confined(&policy, &format!("cat {} > /dev/null", path("write/new"))), 0);
        // Outside the policy: neither directly nor through a link on a
        // writable directory, and nothing written where only reading is.
        assert_ne!(confined(&policy, &format!("cat {}", path("outside/secret"))), 0);
        assert_ne!(confined(&policy, &format!("cat {}", path("write/link"))), 0);
        assert_ne!(confined(&policy, &format!("echo x > {}", path("read/new"))), 0);
        assert_ne!(confined(&policy, &format!("echo x > {}", path("outside/new"))), 0);
        assert!(!dir.join("read/new").exists() && !dir.join("outside/new").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
