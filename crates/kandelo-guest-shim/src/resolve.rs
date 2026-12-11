//! Which guest program a shim stands for.
//!
//! Every shim is the same binary, so its own path says nothing; the program
//! is the path the caller ran. The shim resolves its `argv[0]` as `execvp`
//! does: a name with a slash is a path (relative names against the working
//! directory), and a bare name is the first executable file of that name in
//! `PATH`. The resulting path is the guest path, as named and not
//! canonicalized: the guest resolves its own symbolic links, and
//! `/bin/sh` and `/usr/bin/sh` may be different programs there.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// The guest path for `argv0`, or `None` when no executable of that name is
/// on `path`.
pub fn guest_path(argv0: &[u8], path: Option<&[u8]>, cwd: &[u8]) -> Option<Vec<u8>> {
    if argv0.is_empty() {
        return None;
    }
    if argv0.contains(&b'/') {
        return Some(join(cwd, argv0));
    }
    // POSIX leaves an unset PATH implementation-defined; musl and glibc
    // search this default.
    let search = path.unwrap_or(b"/usr/local/bin:/bin:/usr/bin");
    for dir in search.split(|&b| b == b':') {
        // An empty entry names the working directory.
        let dir = if dir.is_empty() { b"." as &[u8] } else { dir };
        let candidate = join(cwd, &[dir, b"/", argv0].concat());
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &[u8]) -> bool {
    std::fs::metadata(Path::new(OsStr::from_bytes(path)))
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// `name` made absolute against `cwd`, with `.` and empty components
/// removed. `..` is kept: without resolving symbolic links it cannot be
/// removed correctly, and the guest resolves it.
fn join(cwd: &[u8], name: &[u8]) -> Vec<u8> {
    let full = if name.first() == Some(&b'/') {
        name.to_vec()
    } else {
        [cwd, b"/", name].concat()
    };
    let mut out = Vec::with_capacity(full.len());
    for part in full.split(|&b| b == b'/') {
        if part.is_empty() || part == b"." {
            continue;
        }
        out.push(b'/');
        out.extend_from_slice(part);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kandelo-shim-resolve-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_name_with_a_slash_is_a_path() {
        assert_eq!(guest_path(b"/bin/sh", None, b"/x").unwrap(), b"/bin/sh");
        assert_eq!(
            guest_path(b"./tool", None, b"/__w/repo").unwrap(),
            b"/__w/repo/tool"
        );
        assert_eq!(
            guest_path(b"sub//./tool", None, b"/w/").unwrap(),
            b"/w/sub/tool"
        );
        assert_eq!(guest_path(b"../tool", None, b"/w").unwrap(), b"/w/../tool");
    }

    #[test]
    fn a_bare_name_is_the_first_executable_on_path() {
        let dir = temp_dir("path");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // Not executable in a: skipped, as execvp skips it.
        std::fs::write(a.join("tool"), "").unwrap();
        std::fs::write(b.join("tool"), "").unwrap();
        std::fs::set_permissions(b.join("tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // A directory of that name is not a program.
        std::fs::create_dir_all(a.join("dir")).unwrap();
        let path = format!("{}:{}", a.display(), b.display());
        let found = guest_path(b"tool", Some(path.as_bytes()), b"/").unwrap();
        assert_eq!(found, b.join("tool").as_os_str().as_bytes());
        assert_eq!(guest_path(b"dir", Some(path.as_bytes()), b"/"), None);
        assert_eq!(guest_path(b"missing", Some(path.as_bytes()), b"/"), None);
        assert_eq!(guest_path(b"", Some(path.as_bytes()), b"/"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
