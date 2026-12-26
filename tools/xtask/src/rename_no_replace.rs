//! Rename a finished file or directory into place without replacing anything.
//!
//! Two processes can prepare the same path at once. The rename fails if the
//! destination already exists, so neither overwrites the other's result.

use std::io;
use std::path::Path;

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(Into::into)
}

#[cfg(windows)]
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
    }

    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both pointers remain valid NUL-terminated UTF-16 strings for the
    // call. Omitting MOVEFILE_REPLACE_EXISTING preserves the no-replace rule.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    windows
)))]
pub(crate) fn rename_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this host does not provide atomic no-replace rename",
    ))
}

#[cfg(test)]
mod tests {
    use super::rename_no_replace;
    use std::fs;
    use std::io::ErrorKind;

    #[test]
    fn moves_to_a_free_path_and_refuses_an_existing_one() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        let out = dir.path().join("out");
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();

        rename_no_replace(&first, &out).unwrap();
        let error = rename_no_replace(&second, &out).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&out).unwrap(), "first");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second");
    }
}
