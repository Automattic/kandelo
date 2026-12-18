//! `xtask vfs-image check-ci-base-guest`: check the composed guest root of
//! the Kandelo CI base image (images/ci-base/) and list its programs.
//!
//! `images/ci-base/ci-base.kandelo-manifest` declares what the image adds to
//! the partial shell, and `vfs-image build --materialize-lazy` makes every
//! file resident. This checks what the container and its daemon rely on in
//! the result, from the image's own bytes, and writes the program paths the
//! Dockerfile links to the shim (docs/ci-base-image.md).

use super::{edit, lazy_state::LazyState};
use runtime_core::rootfs;
use std::path::Path;
use wasm_posix_shared::mode;

const USAGE: &str = "usage: xtask vfs-image check-ci-base-guest <image> --programs <out>\n\
Checks the CI base image's guest root: no deferred files or archives, /etc/os-release\n\
with ID=kandelo, /bin/sh resolving to dash, and /usr/local holding only directories\n\
owned by the guest user. Writes every program path in /bin, /sbin, /usr/bin and\n\
/usr/sbin to <out>, one per line, sorted: executable regular files and symlinks that\n\
resolve to one.";

/// The guest user: Kandelo's `maker`, as in upstream Homebrew's image.
const GUEST_OWNER: (u32, u32) = (1000, 1000);
const PROGRAM_DIRS: [&str; 4] = ["/bin", "/sbin", "/usr/bin", "/usr/sbin"];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (image, output) = match args {
        [image, flag, output] if flag == "--programs" => (Path::new(image), Path::new(output)),
        _ => return Err(USAGE.into()),
    };
    let disk = edit::load_checked(image)?;
    let result = check(&disk).and_then(|()| programs());
    rootfs::reset();
    let programs = result.map_err(|error| format!("{}: {error}", image.display()))?;
    let mut text = programs.join("\n");
    text.push('\n');
    std::fs::write(output, text).map_err(|error| format!("{}: {error}", output.display()))?;
    eprintln!(
        "check-ci-base-guest: {} programs in {}",
        programs.len(),
        output.display()
    );
    Ok(())
}

fn lstat(path: &str) -> Result<wasm_posix_shared::WasmStat, String> {
    rootfs::lstat(path.as_bytes()).map_err(|error| format!("lstat {path}: {error:?}"))
}

fn check(disk: &[u8]) -> Result<(), String> {
    // A CI job starts a fresh container, so a lazy file would be fetched in
    // every job that touches it.
    let lazy = LazyState::capture()?;
    if !lazy.is_empty() {
        let sample: Vec<String> = lazy
            .files()
            .take(10)
            .map(|(path, ..)| String::from_utf8_lossy(path).into_owned())
            .collect();
        return Err(format!(
            "{} deferred files and {} deferred archives remain: {}",
            lazy.files().count(),
            lazy.archives().count(),
            sample.join(", ")
        ));
    }
    // The runner's OS check reads ID from /etc/*release; it must not be alpine.
    let release = edit::read_resident_file(disk, "/etc/os-release", 64 << 10)?;
    if !String::from_utf8_lossy(&release)
        .lines()
        .any(|line| line == "ID=kandelo")
    {
        return Err("/etc/os-release has no ID=kandelo line".into());
    }
    // ci-base.kandelo-manifest makes /bin/sh dash.
    let shell = rootfs::resolve_read_symlinks(b"/bin/sh")
        .map_err(|error| format!("resolve /bin/sh: {error:?}"))?;
    if shell != b"/usr/bin/dash" {
        return Err(format!(
            "/bin/sh resolves to {}, not /usr/bin/dash",
            String::from_utf8_lossy(&shell)
        ));
    }
    // The daemon serves the container's /usr/local to the guest user, seeded
    // from this tree, which must have that one owner. Shipped images install
    // no files there (docs/filesystem-layout.md).
    let mut pending = vec!["/usr/local".to_owned()];
    while let Some(path) = pending.pop() {
        let stat = lstat(&path)?;
        if stat.st_mode & mode::S_IFMT != mode::S_IFDIR {
            return Err(format!(
                "{path} is not a directory; /usr/local holds only directories"
            ));
        }
        if (stat.st_uid, stat.st_gid) != GUEST_OWNER {
            return Err(format!(
                "{path} is owned by {}:{}, not the guest user {}:{}; declare it in ci-base.kandelo-manifest",
                stat.st_uid, stat.st_gid, GUEST_OWNER.0, GUEST_OWNER.1
            ));
        }
        for name in edit::child_names(&path)? {
            pending.push(format!("{path}/{name}"));
        }
    }
    Ok(())
}

fn executable_file(stat: &wasm_posix_shared::WasmStat) -> bool {
    stat.st_mode & mode::S_IFMT == mode::S_IFREG && stat.st_mode & 0o111 != 0
}

/// Every program path in the program directories, sorted.
fn programs() -> Result<Vec<String>, String> {
    let mut programs = Vec::new();
    for dir in PROGRAM_DIRS {
        for name in edit::child_names(dir)? {
            let path = format!("{dir}/{name}");
            let stat = lstat(&path)?;
            let program = match stat.st_mode & mode::S_IFMT {
                mode::S_IFLNK => rootfs::resolve_read_symlinks(path.as_bytes())
                    .and_then(|target| rootfs::lstat(&target))
                    .is_ok_and(|target| executable_file(&target)),
                _ => executable_file(&stat),
            };
            if program {
                programs.push(path);
            }
        }
    }
    programs.sort();
    Ok(programs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs_image_build::{build, read_manifest};
    use std::fs;
    use wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS;

    fn image(dir: &Path, manifest: &str) -> std::path::PathBuf {
        let path = dir.join("guest.kandelo-manifest");
        fs::write(&path, manifest).unwrap();
        let disk = build(
            &read_manifest(&[path.to_str().unwrap()]).unwrap(),
            dir,
            dir,
            4 << 20,
            KANDELO_REFERENCE_EPOCH_MILLIS,
            format!(r#"{{"kernelAbi":{}}}"#, wasm_posix_shared::ABI_VERSION).as_bytes(),
        )
        .unwrap();
        let image = dir.join("guest.kandelo-disk");
        fs::write(&image, disk).unwrap();
        image
    }

    const GUEST: &str = "/bin d 0755\n/sbin d 0755\n/usr d 0755\n/usr/bin d 0755\n/usr/sbin d 0755\n\
        /etc d 0755\n/etc/os-release f 0644 src=os-release\n\
        /usr/bin/dash f 0755 src=program\n/bin/sh l 0777 target=/usr/bin/dash\n\
        /usr/bin/env f 0755 src=program\n/usr/bin/data f 0644 src=program\n\
        /bin/env l 0777 target=../usr/bin/env\n/bin/dangling l 0777 target=/usr/bin/missing\n\
        /bin/to-data l 0777 target=/usr/bin/data\n/sbin/to-dir l 0777 target=/usr\n\
        /usr/sbin/tool f 0700 src=program\n\
        /usr/local d 0755 1000 1000\n/usr/local/bin d 0755 1000 1000\n";

    #[test]
    fn checks_the_guest_and_lists_its_programs() {
        let _image_state = crate::vfs_image_build::lock_image_state_for_test();
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        fs::write(dir.join("program"), b"\0asm").unwrap();
        fs::write(dir.join("os-release"), "NAME=Kandelo\nID=kandelo\n").unwrap();
        let out = dir.join("programs.txt");
        let check = |manifest: &str| {
            let image = image(dir, manifest);
            run(&[
                image.display().to_string(),
                "--programs".into(),
                out.display().to_string(),
            ])
        };
        check(GUEST).unwrap();
        assert_eq!(
            fs::read_to_string(&out).unwrap(),
            "/bin/env\n/bin/sh\n/usr/bin/dash\n/usr/bin/env\n/usr/sbin/tool\n"
        );

        let error =
            check(&GUEST.replace("/usr/local/bin d 0755 1000 1000", "/usr/local/lib d 0755"))
                .unwrap_err();
        assert!(error.contains("/usr/local/lib is owned by 0:0"), "{error}");
        let error = check(&format!(
            "{GUEST}/usr/local/bin/tool f 0755 1000 1000 src=program\n"
        ))
        .unwrap_err();
        assert!(
            error.contains("/usr/local/bin/tool is not a directory"),
            "{error}"
        );
        let error =
            check(&GUEST.replace("target=/usr/bin/dash", "target=/usr/bin/env")).unwrap_err();
        assert!(error.contains("not /usr/bin/dash"), "{error}");
        fs::write(dir.join("os-release"), "ID=alpine\n").unwrap();
        assert!(check(GUEST).unwrap_err().contains("no ID=kandelo"));
        fs::write(dir.join("os-release"), "ID=kandelo\n").unwrap();
        let error = check(&format!(
            "{GUEST}/usr/bin/lazy f 0755 lazy_url=kandelo-lazy:programs/wasm32/lazy.wasm lazy_size=4\n"
        ))
        .unwrap_err();
        assert!(error.contains("1 deferred files"), "{error}");
    }
}
