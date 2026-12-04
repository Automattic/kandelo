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
use alloc::vec::Vec;
use sha2::{Digest, Sha256};
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use wasm_posix_shared::Errno;

use crate::process::{HostIO, Process};
use crate::syscalls;

/// Where an SDK-translated grouped image lives, by its source's SHA-256.
pub const VARIANT_ROOT: &str = "/usr/libexec/kandelo/memory-group/";

/// The largest variant the kernel reads. ScummVM's largest plugin variant
/// (libscumm) is about 7 MB; the bound keeps a bogus file from claiming a
/// kernel allocation the size of the address space. Below it the read is
/// still an allocation in the kernel's heap, which the smaller demos cap at
/// 64 MiB: it is made fallibly ([`read_whole`]), and a heap that cannot hold
/// the variant answers `ENOMEM`. A channel request never traps.
pub const MAX_VARIANT_BYTES: u64 = 64 * 1024 * 1024;

/// The custom section a side module carries and a program does not: the
/// loader (`host/src/dylink.ts`) reads only `dylink.0`.
const DYLINK_SECTION: &str = "dylink.0";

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
/// a current grouped side-module translation of that library (a grouped
/// program at the address, such as `dlopen("/usr/bin/ffplay")` reaches, is
/// refused); `EFBIG` past [`MAX_VARIANT_BYTES`]; `ENOMEM` when the kernel
/// heap cannot hold the variant.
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
    let variant = read_whole(opened.st_size as usize, |buffer, offset| {
        syscalls::sys_pread(proc, host, fd, buffer, offset as i64)
    })?;
    admit_variant_bytes(&variant, source_sha256)?;
    Ok(Sha256::digest(&variant).into())
}

/// Read `size` bytes through `pread(buffer, offset)` into a buffer the
/// kernel heap may refuse: `ENOMEM` then, never the allocator's abort (the
/// kernel's panic handler is unreachable, so an infallible allocation that
/// fails inside a channel request is undefined behaviour). A file that ends
/// early is `ENOEXEC`.
fn read_whole(
    size: usize,
    mut pread: impl FnMut(&mut [u8], usize) -> Result<usize, Errno>,
) -> Result<Vec<u8>, Errno> {
    let mut variant = Vec::new();
    variant.try_reserve_exact(size).map_err(|_| Errno::ENOMEM)?;
    variant.resize(size, 0);
    let mut filled = 0;
    while filled < size {
        match pread(&mut variant[filled..], filled)? {
            0 => return Err(Errno::ENOEXEC),
            read => filled += read,
        }
    }
    Ok(variant)
}

/// The byte-level half of [`admit_variant`]: a current grouped side-module
/// translation (a `dylink.0` section, layout and ABI) whose recorded source
/// is `source_sha256`. Program variants live under the same root, so a
/// program's grouped image at a library's address is refused here rather
/// than admitted and failed later by the loader.
pub fn admit_variant_bytes(variant: &[u8], source_sha256: &[u8; 32]) -> Result<(), Errno> {
    if wasm_artifact::read_custom_section(variant, DYLINK_SECTION).is_none() {
        return Err(Errno::ENOEXEC);
    }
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
    fn a_variant_the_heap_cannot_hold_is_enomem_not_a_trap() {
        // No allocator can reserve this; the read must answer, not abort.
        let result = read_whole(usize::MAX, |_, _| unreachable!("nothing is read"));
        assert_eq!(result, Err(Errno::ENOMEM));
        // A file that ends before its size is not a variant.
        let short = read_whole(8, |buffer, offset| Ok(if offset == 0 { buffer.len().min(4) } else { 0 }));
        assert_eq!(short, Err(Errno::ENOEXEC));
        let whole = read_whole(3, |buffer, _| { buffer.fill(7); Ok(buffer.len()) });
        assert_eq!(whole, Ok(alloc::vec![7, 7, 7]));
    }

    #[test]
    fn a_module_without_dylink_is_not_a_side_module_variant() {
        // A grouped program image has a layout and an ABI but no dylink.0;
        // the check comes first, so these minimal bytes are refused by it.
        let program = [0u8, b'a', b's', b'm', 1, 0, 0, 0];
        assert_eq!(admit_variant_bytes(&program, &[0; 32]), Err(Errno::ENOEXEC));
        let mut with_dylink = program.to_vec();
        // A custom section: id 0, size, name length, name, no payload.
        with_dylink.extend_from_slice(&[0, 9, 8]);
        with_dylink.extend_from_slice(b"dylink.0");
        assert!(wasm_artifact::read_custom_section(&with_dylink, DYLINK_SECTION).is_some());
        // Past the dylink check, it still lacks a grouped layout.
        assert_eq!(admit_variant_bytes(&with_dylink, &[0; 32]), Err(Errno::ENOEXEC));
    }

    #[test]
    fn bytes_that_are_not_a_grouped_translation_are_refused() {
        // A plain (ordinary) module: no grouped declaration.
        let plain = [0u8, b'a', b's', b'm', 1, 0, 0, 0];
        assert_eq!(admit_variant_bytes(&plain, &[0; 32]), Err(Errno::ENOEXEC));
    }
}
