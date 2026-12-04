//! Admission of a grouped side module's translated variant.
//!
//! A memory-group process runs only translated code: `dlopen` in such a
//! process instantiates the variant `wasm32posix-shared-memory --side-module`
//! produced from the library, never the library's own bytes. The variant is
//! installed at the content address of the library (the SHA-256 of the exact
//! bytes `dlopen` read). The process worker reads the bytes and asks the
//! kernel, through extension request `GROUPED_SIDE_MODULE_V1`, whether the
//! file it read them from is that library's variant. The decision is the one
//! exec makes for a grouped program (`exec_target::prepared_image`
//! `bind_memory_group_image`): the variant's recorded source digest names
//! the library, and its grouped layout and ABI are current. Exec also knows
//! the variant's location; here the kernel checks it:
//! - the file is the trusted content address
//!   [`VARIANT_ROOT`]`<sha256>/program.wasm`, reached without a symbolic
//!   link at any component, and it is a regular file;
//! - the caller's descriptor names that same file.
//!
//! The answer is the SHA-256 of the bytes the kernel validated, so the host
//! instantiates exactly those bytes and no others.

use alloc::string::String;
use alloc::vec;
use sha2::{Digest, Sha256};
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use wasm_posix_shared::Errno;

use crate::process::{HostIO, Process};
use crate::syscalls;

/// Where an SDK-translated grouped image lives, by its source's SHA-256.
pub const VARIANT_ROOT: &str = "/usr/libexec/kandelo/memory-group/";

/// The largest variant the kernel reads. ScummVM's largest plugin variant
/// (libscumm) is about 7 MB; the bound keeps a bogus file from claiming a
/// kernel allocation the size of the address space.
pub const MAX_VARIANT_BYTES: u64 = 64 * 1024 * 1024;

/// The content address of the variant of a library whose bytes hash to
/// `source_sha256`.
pub fn variant_path(source_sha256: &[u8; 32]) -> String {
    let mut path = String::from(VARIANT_ROOT);
    for byte in source_sha256 {
        path.push(char::from_digit(u32::from(byte >> 4), 16).unwrap());
        path.push(char::from_digit(u32::from(byte & 15), 16).unwrap());
    }
    path.push_str("/program.wasm");
    path
}

/// Admit the variant open at `fd` as the translation of the library whose
/// bytes hash to `source_sha256`, and answer the SHA-256 of the variant
/// bytes admitted.
///
/// Errors: `ENOENT` when no variant is installed at the content address;
/// `ELOOP` when a component of it is a symbolic link; `ENOEXEC` when the
/// file there is not a regular file, is not the file `fd` names, or is not
/// a current grouped translation of that library; `EFBIG` past
/// [`MAX_VARIANT_BYTES`].
pub fn admit_variant(
    proc: &mut Process,
    host: &mut dyn HostIO,
    fd: i32,
    source_sha256: &[u8; 32],
) -> Result<[u8; 32], Errno> {
    let path = variant_path(source_sha256);
    let bytes = path.as_bytes();
    // Every component, the last included, is examined without following:
    // a link anywhere would make the content address name another file.
    for end in (1..bytes.len()).filter(|&i| bytes[i] == b'/') {
        let stat = syscalls::sys_lstat(proc, host, &bytes[..end])?;
        match stat.st_mode & S_IFMT {
            S_IFLNK => return Err(Errno::ELOOP),
            S_IFDIR => {}
            _ => return Err(Errno::ENOTDIR),
        }
    }
    let at_address = syscalls::sys_lstat(proc, host, bytes)?;
    match at_address.st_mode & S_IFMT {
        S_IFLNK => return Err(Errno::ELOOP),
        S_IFREG => {}
        _ => return Err(Errno::ENOEXEC),
    }
    let opened = syscalls::sys_fstat(proc, host, fd)?;
    if (opened.st_dev, opened.st_ino) != (at_address.st_dev, at_address.st_ino)
        || opened.st_mode & S_IFMT != S_IFREG
    {
        return Err(Errno::ENOEXEC);
    }
    if opened.st_size > MAX_VARIANT_BYTES {
        return Err(Errno::EFBIG);
    }
    let mut variant = vec![0u8; opened.st_size as usize];
    let mut filled = 0;
    while filled < variant.len() {
        match syscalls::sys_pread(proc, host, fd, &mut variant[filled..], filled as i64)? {
            0 => return Err(Errno::ENOEXEC),
            read => filled += read,
        }
    }
    admit_variant_bytes(&variant, source_sha256)?;
    Ok(Sha256::digest(&variant).into())
}

/// The byte-level half of [`admit_variant`]: a current grouped translation
/// (layout and ABI) whose recorded source is `source_sha256`.
pub fn admit_variant_bytes(variant: &[u8], source_sha256: &[u8; 32]) -> Result<(), Errno> {
    let layout = wasm_artifact::grouped_memory::read_layout(variant).map_err(|_| Errno::ENOEXEC)?;
    if layout.source_sha256 != *source_sha256 {
        return Err(Errno::ENOEXEC);
    }
    if wasm_artifact::read_abi_version(variant) != Some(wasm_posix_shared::ABI_VERSION as i32) {
        return Err(Errno::ENOEXEC);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_content_address_names_the_source_digest() {
        let mut digest = [0u8; 32];
        digest[0] = 0xab;
        digest[31] = 0x01;
        let path = variant_path(&digest);
        assert!(path.starts_with("/usr/libexec/kandelo/memory-group/ab00"));
        assert!(path.ends_with("01/program.wasm"));
        assert_eq!(path.len(), VARIANT_ROOT.len() + 64 + "/program.wasm".len());
    }

    #[test]
    fn bytes_that_are_not_a_grouped_translation_are_refused() {
        // A plain (ordinary) module: no grouped declaration.
        let plain = [0u8, b'a', b's', b'm', 1, 0, 0, 0];
        assert_eq!(admit_variant_bytes(&plain, &[0; 32]), Err(Errno::ENOEXEC));
    }
}
