//! The libraries that a program was linked against, and theirs, found before
//! the program starts, so that the host can have them compiled by then.
//!
//! WHY: the program's own C library finds and opens them (`load_searched` in
//! libc/glue/dlopen.c), but it does so when the program runs. A build starts
//! many compilers at once, whose libraries are over 200 MB, and each would
//! read and compile them itself.
//!
//! This looks where the C library will: beside the library that needs one,
//! `LD_LIBRARY_PATH`, the run paths of the libraries that need it, the
//! program's, then the default directories. It skips relative directories and
//! does not check who may read a file. What it misses or gets wrong costs only
//! time.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use wasm_artifact::library::{Linked, Needs};
use wasm_posix_shared::Errno;
use wasm_posix_shared::program_extensions::loader_v3;

use crate::process::{HostIO, Process};

/// At most this many files are looked for. The whole search is one call of the
/// host's, and the program chose its names and directories.
const MOST_LOOKUPS: usize = 4096;

/// A library that was found.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub path: Vec<u8>,
    /// The version of its content, or 0 if it has none yet or may not be
    /// shared. What it needs is then not known.
    pub version: i32,
    run_paths: Vec<Vec<u8>>,
    /// The library that needs it, unless the program does.
    needer: Option<usize>,
}

/// The directories of `list`.
fn directories(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| matches!(byte, b':' | b'\n'))
        .filter(|directory| !directory.is_empty())
}

fn directory_of(file: &[u8]) -> &[u8] {
    &file[..file.iter().rposition(|byte| *byte == b'/').unwrap_or(0)]
}

/// The run path directory `directory` of `file`, with `$ORIGIN` and
/// `${ORIGIN}` replaced by the directory of `file`.
///
/// WHY: `$ORIGIN` is not in POSIX, but the C library supports it, for the
/// reason given at `run_path_directory` in libc/glue/dlopen.c. This has to look
/// where the C library will.
fn expand(directory: &[u8], file: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = directory;
    while let Some((&first, after)) = rest.split_first() {
        if let Some(after) = rest
            .strip_prefix(b"$ORIGIN")
            .or_else(|| rest.strip_prefix(b"${ORIGIN}"))
        {
            out.extend_from_slice(directory_of(file));
            rest = after;
        } else {
            out.push(first);
            rest = after;
        }
    }
    out
}

/// Find what the program at `path` was linked against. `look` answers the
/// version of the regular file at a path and what it needs, or `None` if there
/// is no such file.
pub fn search(
    path: &[u8],
    linked: &Linked<'_>,
    library_path: &[u8],
    mut look: impl FnMut(&[u8]) -> Option<(i32, Needs)>,
) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    let mut names: Vec<(Vec<u8>, Option<usize>)> = linked
        .libraries
        .iter()
        .map(|name| (name.to_vec(), None))
        .collect();
    let mut seen = BTreeSet::new();
    let mut lookups = 0;
    let mut next = 0;
    while let Some((name, needer)) = names.get(next).cloned() {
        next += 1;
        if !seen.insert(name.clone()) {
            continue;
        }
        let mut places = Vec::new();
        if name.contains(&b'/') {
            places.push(name);
        } else {
            let mut add = |directory: &[u8]| places.push([directory, b"/", &name].concat());
            if let Some(library) = needer {
                add(directory_of(&found[library].path));
            }
            directories(library_path).for_each(&mut add);
            for library in core::iter::successors(needer, |&library| found[library].needer) {
                let Found {
                    path, run_paths, ..
                } = &found[library];
                run_paths
                    .iter()
                    .flat_map(|list| directories(list))
                    .for_each(|directory| add(&expand(directory, path)));
            }
            directories(linked.run_path).for_each(|directory| add(&expand(directory, path)));
            directories(loader_v3::LIBRARY_PATH.as_bytes()).for_each(&mut add);
        }
        for path in places.into_iter().filter(|path| path.starts_with(b"/")) {
            if lookups == MOST_LOOKUPS {
                return found;
            }
            lookups += 1;
            if let Some((version, needs)) = look(&path) {
                names.extend(
                    needs
                        .libraries
                        .into_iter()
                        .map(|name| (name, Some(found.len()))),
                );
                found.push(Found {
                    path,
                    version,
                    run_paths: needs.run_paths,
                    needer,
                });
                break;
            }
        }
    }
    found
}

/// The libraries that `target` of the request `request` was linked against.
/// `inspector` is the process whose view of the files a host gets.
pub fn of_exec_request(
    proc: &Process,
    inspector: &Process,
    host: &mut dyn HostIO,
    request: u32,
    target: u32,
) -> Result<Vec<Found>, Errno> {
    let program = crate::exec_target::artifact_bytes(proc, proc.pid, target)?;
    let linked = wasm_artifact::library::linked(program);
    if linked.libraries.is_empty() {
        return Ok(Vec::new());
    }
    let request = proc.exec_requests.get(request)?;
    let environment = request.environment();
    let library_path = environment
        .iter()
        .find_map(|entry| entry.strip_prefix(b"LD_LIBRARY_PATH="))
        .unwrap_or_default();
    // Its build for a memory group is another file, which nobody links beside
    // the libraries.
    let path = proc
        .prepared_exec_targets
        .get(request.target().unwrap_or(target))?
        .path();
    Ok(search(path, &linked, library_path, |path| {
        crate::syscalls::inspect_namespace_library(inspector, host, path)
            .ok()
            .flatten()
    }))
}

/// Append `libraries` to `out`, each as its version, the length of its path and
/// the path, as many as `capacity` bytes hold.
pub fn encode(libraries: &[Found], capacity: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for Found { path, version, .. } in libraries {
        if out.len() + 8 + path.len() > capacity {
            break;
        }
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: &[u8] = b"libtop.so";

    fn needs(libraries: &[&str], run_path: &str) -> Needs {
        Needs {
            libraries: libraries
                .iter()
                .map(|name| name.as_bytes().to_vec())
                .collect(),
            run_paths: alloc::vec![run_path.into()],
        }
    }

    /// What `/opt/bin/program` with `run_path` finds of libtop.so, which needs
    /// libbase.so and has a run path of its own, among the `files`.
    fn found(run_path: &str, library_path: &str, files: &[&str]) -> Vec<alloc::string::String> {
        let linked = Linked {
            libraries: alloc::vec![TOP],
            run_path: run_path.as_bytes(),
        };
        search(
            b"/opt/bin/program",
            &linked,
            library_path.as_bytes(),
            |path| {
                let path = core::str::from_utf8(path).unwrap();
                let place = files.iter().position(|file| *file == path)?;
                Some((
                    place as i32 + 1,
                    if path.ends_with("top.so") {
                        needs(&["libbase.so", "libtop.so"], "${ORIGIN}/deep")
                    } else {
                        needs(&[], "")
                    },
                ))
            },
        )
        .into_iter()
        .map(|library| alloc::string::String::from_utf8(library.path).unwrap())
        .collect()
    }

    #[test]
    fn libraries_are_found_where_libc_finds_them() {
        let default = ["/usr/lib/libtop.so", "/usr/lib/libbase.so"];
        assert_eq!(found("", "", &default), default);
        for (run_path, library_path, first, other) in [
            ("/run", "", ["/run/libtop.so", "/run/libbase.so"], None),
            (
                "relative:$ORIGIN/../lib",
                "",
                ["/opt/bin/../lib/libtop.so", "/opt/bin/../lib/libbase.so"],
                None,
            ),
            (
                "/run",
                "relative:/env",
                ["/env/libtop.so", "/env/libbase.so"],
                Some("/run/libtop.so"),
            ),
            // Beside the library that needs it comes before the environment.
            (
                "/run",
                "/env",
                ["/run/libtop.so", "/run/libbase.so"],
                Some("/env/libbase.so"),
            ),
            // In the run path of that library.
            ("/run", "", ["/run/libtop.so", "/run/deep/libbase.so"], None),
        ] {
            let files: Vec<&str> = first.into_iter().chain(other).chain(default).collect();
            assert_eq!(found(run_path, library_path, &files), first);
        }
        assert_eq!(found("", "", &default[..1]), &default[..1]);
        assert!(found("", "", &[]).is_empty());
    }

    #[test]
    fn a_program_cannot_make_the_search_long() {
        let run_path = "/a:".repeat(3 * MOST_LOOKUPS);
        let linked = Linked {
            libraries: alloc::vec![TOP, b"other"],
            run_path: run_path.as_bytes(),
        };
        let mut looked = 0;
        assert!(
            search(b"/bin/program", &linked, b"", |_| {
                looked += 1;
                None
            })
            .is_empty()
        );
        assert_eq!(looked, MOST_LOOKUPS);
    }

    #[test]
    fn an_answer_holds_only_whole_libraries() {
        let library = |path: &[u8]| Found {
            path: path.to_vec(),
            version: 7,
            run_paths: Vec::new(),
            needer: None,
        };
        let libraries = [library(b"/a"), library(b"/bc")];
        let one = b"\x07\0\0\0\x02\0\0\0/a";
        assert_eq!(encode(&libraries, 20), one);
        assert_eq!(
            encode(&libraries, 21),
            [&one[..], b"\x07\0\0\0\x03\0\0\0/bc"].concat()
        );
    }
}
