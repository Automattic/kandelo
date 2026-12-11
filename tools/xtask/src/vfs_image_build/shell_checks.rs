//! Validate the shell's contracts at the point where they can still prevent publication.

use super::{Content, Entry, archives::PlannedArchive, canonical_path, compose::read_resident};
use runtime_core::rootfs::{self, ByteReq};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::Path;
use wasm_posix_shared::{Errno, WasmStat, mode};

const TERMINAL_SESSION: &str = "/etc/kandelo/experimental-terminal-session.json";
const EXCHANGE_DIRECTORY: &str = "/etc/kandelo/exchange-handlers.d";
const BASH_ALIASES: [&str; 2] = ["/bin/bash", "/bin/sh"];

#[derive(Deserialize)]
struct SessionOwner {
    kind: String,
    version: u32,
    package: String,
}

fn check_session_owner(bytes: &[u8], owner: &str) -> Result<(), String> {
    let document: SessionOwner = serde_json::from_slice(bytes)
        .map_err(|error| format!("invalid activity declaration: {error}"))?;
    if document.kind != "kandelo-package-sessions" || document.version != 1 {
        return Err("unsupported activity declaration kind or version".into());
    }
    if document.package != owner {
        return Err(format!(
            "activity belongs to {}, expected {owner}",
            document.package
        ));
    }
    Ok(())
}

pub(super) fn bind_sessions(entries: &mut [Entry], repo: &Path) -> Result<(), String> {
    for entry in entries {
        let (owner, source) = if entry
            .path
            .starts_with("/usr/share/kandelo/session-clients/")
        {
            match &entry.content {
                Content::File(Some(path)) => (entry.id.as_deref(), path),
                _ => return Err(format!("{}: client activity requires src=", entry.location)),
            }
        } else if entry.path.starts_with("/usr/share/kandelo/sessions/") {
            match &entry.content {
                Content::Artifact {
                    path,
                    lazy_url: None,
                    ..
                } => (entry.package.as_deref(), path),
                _ => {
                    return Err(format!(
                        "{}: activity requires an eager artifact=",
                        entry.location
                    ));
                }
            }
        } else {
            continue;
        };
        let owner =
            owner.ok_or_else(|| format!("{}: activity is missing its owner", entry.location))?;
        let source = repo.join(source);
        let bytes =
            crate::local_build::read_stable_file(&source, 1, 65_536, "activity declaration")?;
        check_session_owner(&bytes, owner)
            .map_err(|error| format!("{}: {}: {error}", entry.location, source.display()))?;
        entry.content = Content::Generated(bytes);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TerminalSession {
    version: u32,
    kind: String,
    initial: TerminalProgram,
    #[serde(default, deserialize_with = "read_after_exit")]
    after_exit: Option<TerminalProgram>,
}

fn read_after_exit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<TerminalProgram>, D::Error> {
    TerminalProgram::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalProgram {
    path: String,
    argv: Vec<String>,
    #[serde(rename = "uid")]
    _uid: u32,
    #[serde(rename = "gid")]
    _gid: u32,
}

impl TerminalSession {
    fn programs(bytes: &[u8]) -> Result<Vec<TerminalProgram>, String> {
        let session: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid experimental terminal session: {error}"))?;
        if session.version != 1 || session.kind != "kandelo-experimental-terminal-session" {
            return Err("experimental terminal session kind or version is unsupported".into());
        }
        let mut programs = vec![session.initial];
        programs.extend(session.after_exit);
        for program in &programs {
            if program.path == "/" || program.path.len() > 4096 || !canonical_path(&program.path) {
                return Err(format!(
                    "invalid experimental terminal program path {:?}",
                    program.path
                ));
            }
            if !(1..=64).contains(&program.argv.len())
                || program
                    .argv
                    .iter()
                    .any(|arg| arg.is_empty() || arg.len() > 4096 || arg.contains('\0'))
                || program.argv.iter().map(String::len).sum::<usize>() > 65_536
            {
                return Err(format!(
                    "invalid experimental terminal arguments for {}",
                    program.path
                ));
            }
        }
        Ok(programs)
    }
}

fn executable(path: &str) -> Result<WasmStat, String> {
    let target = rootfs::resolve_read_symlinks(path.as_bytes())
        .map_err(|error| format!("resolve configured executable {path}: {error:?}"))?;
    let stat = rootfs::lstat(&target)
        .map_err(|error| format!("stat configured executable {path}: {error:?}"))?;
    if stat.st_mode & mode::S_IFMT != mode::S_IFREG || stat.st_mode & 0o111 == 0 {
        return Err(format!("{path} must resolve to an executable regular file"));
    }
    Ok(stat)
}

fn check_bash_aliases(deferred: bool) -> Result<(), String> {
    let mut inode = None;
    for path in BASH_ALIASES {
        let stat = executable(path)?;
        let target = rootfs::resolve_read_symlinks(path.as_bytes())
            .map_err(|error| format!("resolve {path}: {error:?}"))?;
        let info =
            rootfs::lazy_info(&target).map_err(|error| format!("inspect {path}: {error:?}"))?;
        if info.0 != deferred
            || inode
                .replace(stat.st_ino)
                .is_some_and(|old| old != stat.st_ino)
        {
            return Err(format!(
                "{path} must resolve to the same Bash inode with deferred={deferred}"
            ));
        }
    }
    Ok(())
}

pub(super) fn check_base(
    source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), String> {
    check_terminal(source)?;
    let dir = rootfs::lstat(EXCHANGE_DIRECTORY.as_bytes())
        .map_err(|error| format!("source rootfs is missing {EXCHANGE_DIRECTORY}: {error:?}"))?;
    if dir.st_mode & mode::S_IFMT != mode::S_IFDIR {
        return Err(format!("{EXCHANGE_DIRECTORY} must be a directory"));
    }
    check_bash_aliases(true)
}

pub(super) fn check_terminal(
    source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), String> {
    let (_, bytes) = read_resident(TERMINAL_SESSION, 65_536, source)?;
    for program in TerminalSession::programs(&bytes)? {
        executable(&program.path)?;
    }
    Ok(())
}

pub(super) fn check_stage(
    entries: &[Entry],
    archives: &[PlannedArchive<'_>],
    repo: &Path,
    mut source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), String> {
    for archive in archives
        .iter()
        .filter(|archive| archive.id() == Some("ca-certificates"))
    {
        archive.verify_resident_replacements(&mut source)?;
    }
    for entry in entries {
        if let Some(name) = entry
            .path
            .strip_prefix(EXCHANGE_DIRECTORY)
            .and_then(|path| path.strip_prefix('/'))
        {
            let Content::File(Some(path)) = &entry.content else {
                return Err(format!(
                    "{}: exchange rule {name} must declare a source file",
                    entry.location
                ));
            };
            if entry.uid != 0 || entry.mode & 0o022 != 0 {
                return Err(format!(
                    "{}: exchange rule {name} must be root owned and must deny group and world writes",
                    entry.location
                ));
            }
            let path = repo.join(path);
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let handler = text
                .lines()
                .filter_map(|line| line.strip_prefix("run "))
                .find(|path| {
                    *path != "/" && canonical_path(path) && !path.chars().any(char::is_whitespace)
                })
                .ok_or_else(|| format!("exchange rule {name} needs an absolute handler path"))?;
            executable(handler).map_err(|error| format!("exchange rule {name}: {error}"))?;
        }
    }
    Ok(())
}

pub(super) fn check_result(
    source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), String> {
    check_bash_aliases(false)?;
    for path in ["/etc/gitconfig", "/etc/profile"] {
        let stat = rootfs::lstat(path.as_bytes())
            .map_err(|error| format!("shell is missing {path}: {error:?}"))?;
        if stat.st_mode & mode::S_IFMT != mode::S_IFREG {
            return Err(format!("{path} must be a regular file"));
        }
    }
    let path = "/home/projects";
    let projects = rootfs::lstat(path.as_bytes())
        .map_err(|error| format!("shell is missing {path}: {error:?}"))?;
    if projects.st_mode != mode::S_IFDIR | 0o755
        || projects.st_uid != 1000
        || projects.st_gid != 1000
    {
        return Err(format!(
            "{path} must be a directory with mode 0755 and owner 1000:1000"
        ));
    }
    let (_, demo) = read_resident("/etc/kandelo/demo.json", 256 << 10, source)?;
    let config: serde_json::Value = serde_json::from_slice(&demo)
        .map_err(|error| format!("invalid composed shell demo: {error}"))?;
    let profiles = config["profiles"]
        .as_object()
        .ok_or("missing composed shell demo profiles")?;
    for (name, profile) in profiles {
        if let Some(command) = profile["init"]["shellCommand"].as_str()
            && let Some(path) = command
                .split_ascii_whitespace()
                .find(|word| !word.contains('='))
            && path.starts_with('/')
        {
            executable(path).map_err(|error| format!("demo profile {name}: {error}"))?;
        }
    }
    Ok(())
}

pub(super) fn check_eager_programs(
    inherited: &BTreeSet<String>,
    current: &BTreeSet<String>,
) -> Result<(), String> {
    let bash = executable(BASH_ALIASES[0])?;
    for path in current.difference(inherited) {
        let stat = rootfs::lstat(path.as_bytes())
            .map_err(|error| format!("stat eager program {path}: {error:?}"))?;
        if stat.st_ino != bash.st_ino {
            return Err(format!(
                "shell programs added by the overlay must be deferred: {path}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_activity_ownership_before_installing_source_bytes() {
        let session = br#"{"kind":"kandelo-package-sessions","version":1,"package":"termchat","offers":[],"joins":[]}"#;
        check_session_owner(session, "termchat").unwrap();
        assert!(
            check_session_owner(session, "less")
                .unwrap_err()
                .contains("expected less")
        );
    }

    #[test]
    fn validates_the_inherited_terminal_declaration() {
        let good = r#"{"version":1,"kind":"kandelo-experimental-terminal-session","initial":{"path":"/bin/login","argv":["login","-p"],"uid":0,"gid":0}}"#;
        assert_eq!(
            TerminalSession::programs(good.as_bytes()).unwrap()[0].path,
            "/bin/login"
        );
        assert!(
            TerminalSession::programs(good.replace("/bin/login", "/bin/../login").as_bytes())
                .is_err()
        );
        assert!(TerminalSession::programs(good.replace("\"-p\"", "\"\"").as_bytes()).is_err());
    }
}
