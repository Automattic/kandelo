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

    fn no_image(_: ByteReq, _: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::EIO)
    }

    /// Build a rootfs in memory from manifest lines (blank lines are skipped)
    /// whose `src=` files live in a fresh directory, then run `check` against
    /// it with that directory as the repository.
    fn with_rootfs<T>(
        lines: &[&str],
        files: &[(&str, &[u8])],
        check: impl FnOnce(&Path) -> T,
    ) -> T {
        let _image_state = super::super::lock_image_state_for_test();
        let work = tempfile::tempdir().unwrap();
        for (name, bytes) in files {
            std::fs::write(work.path().join(name), bytes).unwrap();
        }
        let entries: Vec<_> = lines
            .iter()
            .filter_map(|line| super::super::parse_entry(line, "fixture".into()).unwrap())
            .collect();
        rootfs::reset();
        rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        super::super::apply_entries(&entries, work.path(), work.path(), None, &mut 0x7fff_0000)
            .unwrap();
        let result = check(work.path());
        rootfs::reset();
        result
    }

    const SESSION: &str = r#"{"version":1,"kind":"kandelo-experimental-terminal-session","initial":{"path":"/bin/login","argv":["login","-p"],"uid":0,"gid":0}}"#;

    fn terminal(session: &str, login: &str) -> Result<(), String> {
        with_rootfs(
            &[
                "/bin d 0755",
                "/bin/bash f 0755 src=program",
                "/etc d 0755",
                "/etc/kandelo d 0755",
                "/etc/kandelo/experimental-terminal-session.json f 0644 src=session",
                login,
            ],
            &[("session", session.as_bytes()), ("program", b"#!fixture\n")],
            |_| check_terminal(no_image),
        )
    }

    #[test]
    fn terminal_programs_must_be_executable_regular_files() {
        terminal(SESSION, "/bin/login f 0755 src=program").unwrap();
        terminal(SESSION, "/bin/login l 0777 target=bash").unwrap();
        for login in [
            "",
            "/bin/login l 0777 target=/bin/missing",
            "/bin/login f 0644 src=program",
            "/bin/login d 0755",
        ] {
            let error = terminal(SESSION, login).unwrap_err();
            assert!(error.contains("/bin/login"), "{login:?}: {error}");
        }
        let error = terminal(SESSION, "/bin/login f 0644 src=program").unwrap_err();
        assert!(
            error.contains("must resolve to an executable regular file"),
            "{error}"
        );

        // The program run after the first exits is held to the same rule.
        let after_exit = SESSION.replace(
            "}}",
            r#"},"afterExit":{"path":"/bin/relogin","argv":["login"],"uid":0,"gid":0}}"#,
        );
        let error = terminal(&after_exit, "/bin/login f 0755 src=program").unwrap_err();
        assert!(error.contains("/bin/relogin"), "{error}");

        let error = with_rootfs(&["/etc d 0755"], &[], |_| check_terminal(no_image)).unwrap_err();
        assert!(error.contains(TERMINAL_SESSION), "{error}");
    }

    fn bash_aliases(sh: &str, bash: &str, link: bool, deferred: bool) -> Result<(), String> {
        with_rootfs(&["/bin d 0755", bash, sh], &[("bash", b"#!bash\n")], |_| {
            if link {
                rootfs::link(b"/bin/bash", b"/bin/sh").unwrap();
            }
            check_bash_aliases(deferred)
        })
    }

    #[test]
    fn bash_and_sh_must_share_one_inode_with_the_expected_residency() {
        let resident = "/bin/bash f 0755 src=bash";
        let lazy = "/bin/bash f 0755 lazy_url=kandelo-lazy:bash lazy_size=7";
        bash_aliases("/bin/sh l 0777 target=bash", resident, false, false).unwrap();
        bash_aliases("/bin/sh l 0777 target=/bin/bash", resident, false, false).unwrap();
        bash_aliases("", resident, true, false).unwrap();
        bash_aliases("/bin/sh l 0777 target=bash", lazy, false, true).unwrap();

        let error = bash_aliases("/bin/sh f 0755 src=bash", resident, false, false).unwrap_err();
        assert!(
            error.contains("must resolve to the same Bash inode"),
            "{error}"
        );
        let error = bash_aliases("/bin/sh l 0777 target=bash", resident, false, true).unwrap_err();
        assert!(error.contains("deferred=true"), "{error}");
        let error = bash_aliases("/bin/sh l 0777 target=bash", lazy, false, false).unwrap_err();
        assert!(error.contains("deferred=false"), "{error}");
        let error = bash_aliases("", resident, false, false).unwrap_err();
        assert!(error.contains("/bin/sh"), "{error}");
    }

    const SHELL_RESULT: [&str; 10] = [
        "/bin d 0755",
        "/bin/bash f 0755 src=bash",
        "/bin/sh l 0777 target=bash",
        "/etc d 0755",
        "/etc/gitconfig f 0644 src=text",
        "/etc/profile f 0644 src=text",
        "/etc/kandelo d 0755",
        "/etc/kandelo/demo.json f 0644 src=demo",
        "/home d 0755",
        "/home/projects d 0755 1000 1000",
    ];

    /// `check_result` on the composed shell, with the declaration of `path`
    /// replaced by `line` (or removed when `line` is empty).
    fn shell_result(path: &str, line: &str) -> Result<(), String> {
        let prefix = format!("{path} ");
        let lines: Vec<_> = SHELL_RESULT
            .iter()
            .map(|entry| {
                if entry.starts_with(&prefix) {
                    line
                } else {
                    entry
                }
            })
            .collect();
        let demo = br#"{"profiles":{"shell":{"init":{"shellCommand":"TERM=xterm /bin/bash -l"}}}}"#;
        with_rootfs(
            &lines,
            &[
                ("bash", b"#!bash\n"),
                ("text", b"# fixture\n"),
                ("demo", demo),
            ],
            |_| check_result(no_image),
        )
    }

    #[test]
    fn composed_shell_requires_its_projects_directory_and_profiles() {
        shell_result("/home/projects", "/home/projects d 0755 1000 1000").unwrap();
        for line in [
            "/home/projects d 0700 1000 1000",
            "/home/projects d 0775 1000 1000",
            "/home/projects d 2755 1000 1000",
            "/home/projects d 0755",
            "/home/projects d 0755 1000 0",
            "/home/projects d 0755 0 1000",
            "/home/projects f 0755 1000 1000 src=text",
            "/home/projects l 0777 1000 1000 target=/tmp",
        ] {
            let error = shell_result("/home/projects", line).unwrap_err();
            assert!(
                error.contains(
                    "/home/projects must be a directory with mode 0755 and owner 1000:1000"
                ),
                "{line}: {error}"
            );
        }
        let error = shell_result("/home/projects", "").unwrap_err();
        assert!(error.contains("shell is missing /home/projects"), "{error}");

        for path in ["/etc/gitconfig", "/etc/profile"] {
            let error = shell_result(path, "").unwrap_err();
            assert!(
                error.contains(&format!("shell is missing {path}")),
                "{error}"
            );
            for line in [
                format!("{path} d 0755"),
                format!("{path} l 0777 target=kandelo"),
            ] {
                let error = shell_result(path, &line).unwrap_err();
                assert!(
                    error.contains(&format!("{path} must be a regular file")),
                    "{line}: {error}"
                );
            }
        }
    }

    #[test]
    fn overlay_programs_must_be_deferred_unless_they_are_bash() {
        let lines = [
            "/bin d 0755",
            "/bin/bash f 0755 src=program",
            "/usr d 0755",
            "/usr/bin d 0755",
            "/usr/bin/new f 0755 src=program",
        ];
        let set = |paths: &[&str]| {
            paths
                .iter()
                .map(|path| path.to_string())
                .collect::<BTreeSet<_>>()
        };
        with_rootfs(&lines, &[("program", b"\0asm\x01\0\0\0")], |_| {
            rootfs::link(b"/bin/bash", b"/bin/sh").unwrap();
            let inherited = set(&["/bin/bash"]);
            check_eager_programs(&inherited, &set(&["/bin/bash"])).unwrap();
            check_eager_programs(&inherited, &set(&["/bin/bash", "/bin/sh"])).unwrap();
            check_eager_programs(
                &set(&["/bin/bash", "/usr/bin/new"]),
                &set(&["/usr/bin/new"]),
            )
            .unwrap();
            let error =
                check_eager_programs(&inherited, &set(&["/bin/bash", "/usr/bin/new"])).unwrap_err();
            assert!(
                error
                    .contains("shell programs added by the overlay must be deferred: /usr/bin/new"),
                "{error}"
            );
        });
    }

    #[test]
    fn exchange_rules_are_root_owned_and_name_an_executable_handler() {
        let check = |rule: &str, text: &str| {
            with_rootfs(
                &[
                    "/usr d 0755",
                    "/usr/libexec d 0755",
                    "/usr/libexec/handler f 0755 src=handler",
                    "/usr/libexec/data f 0644 src=handler",
                ],
                &[("handler", b"#!handler\n"), ("rule", text.as_bytes())],
                |repo| {
                    let stage: Vec<_> = super::super::parse_entry(rule, "rules line 1".into())
                        .unwrap()
                        .into_iter()
                        .collect();
                    check_stage(&stage, &[], repo, no_image)
                },
            )
        };
        let rule = "/etc/kandelo/exchange-handlers.d/demo f 0644 src=rule";
        let handler = "match application/x-demo\nrun /usr/libexec/handler\n";
        check(rule, handler).unwrap();
        check(&rule.replace("0644", "0444"), handler).unwrap();

        let error = check("/etc/kandelo/exchange-handlers.d/demo f 0644", handler).unwrap_err();
        assert!(
            error.contains("exchange rule demo must declare a source file"),
            "{error}"
        );
        for bad in [
            rule.replace("0644", "0644 1000 0"),
            rule.replace("0644", "0664"),
            rule.replace("0644", "0646"),
        ] {
            let error = check(&bad, handler).unwrap_err();
            assert!(
                error.contains("must be root owned and must deny group and world writes"),
                "{bad}: {error}"
            );
        }
        for text in [
            "match application/x-demo\n",
            "run handler\n",
            "run /\n",
            "run /usr/../handler\n",
        ] {
            let error = check(rule, text).unwrap_err();
            assert!(
                error.contains("exchange rule demo needs an absolute handler path"),
                "{text:?}: {error}"
            );
        }
        for (text, expected) in [
            (
                "run /usr/libexec/data\n",
                "must resolve to an executable regular file",
            ),
            ("run /usr/libexec/missing\n", "/usr/libexec/missing"),
            (
                "run /usr/libexec\n",
                "must resolve to an executable regular file",
            ),
        ] {
            let error = check(rule, text).unwrap_err();
            assert!(
                error.starts_with("exchange rule demo: ") && error.contains(expected),
                "{text:?}: {error}"
            );
        }
    }
}
