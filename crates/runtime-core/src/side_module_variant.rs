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

use wasm_artifact::facts::MarkerAnswer;
use wasm_artifact::grouped_memory::{scan_side_module_variant, ScanError};

use crate::process::{HostIO, Process};
use crate::syscalls;

/// Where an SDK-translated grouped image lives, by its source's SHA-256.
pub const VARIANT_ROOT: &str = "/usr/libexec/kandelo/memory-group/";

/// The largest variant the kernel scans. ScummVM's largest plugin variant
/// (libscumm) is about 7 MB. The scan holds no more than [`SCAN_WINDOW`]
/// whatever the size, so this bounds the work one request can ask for (a
/// read and a SHA-256 of the file), not memory.
pub const MAX_VARIANT_BYTES: u64 = 64 * 1024 * 1024;

/// The kernel's only allocation for an admission: the window the variant is
/// streamed through. A single entry the scan decodes (an import group, an
/// export, the marker body, a section name) must fit in half of it.
///
/// Why a fixed window: request 606 is reachable by guest code (the channel
/// it travels on is guest memory, so the kernel cannot tell the worker's
/// request from a raw `syscall(606, ...)`), and the kernel heap never
/// shrinks. A guest can therefore make the kernel scan any variant it can
/// open, as often as it likes; it must not be able to grow the heap by the
/// size of the file. What the guest learns is the SHA-256 of a root-owned
/// file it already holds open, which it could compute itself.
pub const SCAN_WINDOW: usize = 64 * 1024;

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
/// heap cannot hold the [`SCAN_WINDOW`].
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
    admit_stream(opened.st_size, source_sha256, |buffer, offset| {
        syscalls::sys_pread(proc, host, fd, buffer, offset as i64)
    })
}

/// [`admit_variant`] for the host, which compiles a library's variant before
/// a program asks for it. `proc` is the inspecting root process, and the file
/// is found and read by its content address instead of a descriptor. The
/// answer is the SHA-256 of the bytes admitted, so a file replaced meanwhile
/// is noticed when the host reads other bytes.
pub fn admit_installed_variant(
    proc: &Process,
    host: &mut dyn HostIO,
    source_sha256: &[u8; 32],
) -> Result<[u8; 32], Errno> {
    let path = variant_path(source_sha256);
    let bytes = path.as_bytes();
    let mut size = 0;
    for end in (1..=bytes.len()).filter(|&i| i == bytes.len() || bytes[i] == b'/') {
        let stat = syscalls::inspect_namespace_stat(proc, host, &bytes[..end], false)?;
        match (stat.st_mode & S_IFMT, end == bytes.len()) {
            (S_IFLNK, _) => return Err(Errno::ELOOP),
            (S_IFDIR, false) => {}
            (S_IFREG, true) => size = stat.st_size,
            (_, true) => return Err(Errno::ENOEXEC),
            _ => return Err(Errno::ENOTDIR),
        }
    }
    if size > MAX_VARIANT_BYTES {
        return Err(Errno::EFBIG);
    }
    admit_stream(size, source_sha256, |buffer, offset| {
        syscalls::inspect_namespace_read_file(proc, host, bytes, offset as i64, buffer)
    })
}

/// The byte-level half of [`admit_variant`]: stream `size` bytes through
/// `pread(buffer, offset)` and admit them as a current grouped side-module
/// translation (a `dylink.0` section, the grouped layout, the ABI marker)
/// whose recorded source is `source_sha256`. Answers the SHA-256 of the bytes
/// read. Program variants live under the same root, so a program's grouped
/// image at a library's address is refused here (no `dylink.0`) rather than
/// admitted and failed later by the loader.
///
/// The ABI marker may be a wrapper that returns another function's constant
/// (`wasm_artifact::facts::read_marker_body`). The callee's body can come
/// before the wrapper's, so each wrapper costs another pass, which must read
/// the same bytes as the first (same SHA-256) or the file changed under the
/// admission: `ENOEXEC`. Today's variants answer on the first pass.
fn admit_stream(
    size: u64,
    source_sha256: &[u8; 32],
    mut pread: impl FnMut(&mut [u8], usize) -> Result<usize, Errno>,
) -> Result<[u8; 32], Errno> {
    let mut window = Vec::new();
    window.try_reserve_exact(SCAN_WINDOW).map_err(|_| Errno::ENOMEM)?;
    window.resize(SCAN_WINDOW, 0);
    let mut admitted: Option<[u8; 32]> = None;
    let mut marker = None;
    for _ in 0..=wasm_artifact::facts::MAX_MARKER_WRAPPER_DEPTH {
        let mut hasher = Sha256::new();
        let scan = scan_side_module_variant(
            size,
            &mut window,
            marker,
            |buffer, offset| pread(buffer, offset as usize),
            |bytes| hasher.update(bytes),
        )
        .map_err(|error| match error {
            ScanError::Read(errno) => errno,
            ScanError::Refused(_) => Errno::ENOEXEC,
        })?;
        let digest: [u8; 32] = hasher.finalize().into();
        match admitted {
            Some(first) if first != digest => return Err(Errno::ENOEXEC),
            Some(_) => {}
            None => {
                if !scan.dylink || scan.layout.source_sha256 != *source_sha256 {
                    return Err(Errno::ENOEXEC);
                }
                admitted = Some(digest);
            }
        }
        match scan.marker {
            Some(MarkerAnswer::Constant(version)) => {
                return if version == wasm_posix_shared::ABI_VERSION as i32 {
                    Ok(digest)
                } else {
                    Err(Errno::ENOEXEC)
                };
            }
            Some(MarkerAnswer::Call(callee)) => marker = Some(callee),
            None => return Err(Errno::ENOEXEC),
        }
    }
    Err(Errno::ENOEXEC)
}

/// [`admit_stream`] over bytes in memory (tests).
#[cfg(test)]
fn admit_variant_bytes(variant: &[u8], source_sha256: &[u8; 32]) -> Result<[u8; 32], Errno> {
    admit_stream(variant.len() as u64, source_sha256, |buffer, offset| {
        let available = variant.get(offset..).unwrap_or_default();
        let read = available.len().min(buffer.len());
        buffer[..read].copy_from_slice(&available[..read]);
        Ok(read)
    })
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

    use wasm_posix_shared::program_extensions::{
        memory_group_cow_v1 as cow, memory_group_growth_v1 as growth, memory_group_v3 as group,
    };

    const SOURCE: [u8; 32] = [0x5a; 32];

    /// A grouped side-module variant as the translator shapes one: the
    /// group's memory, growth and copy-on-write imports, a `dylink.0`
    /// section, the grouped declaration naming `SOURCE`, passive data, and
    /// an `__abi_version` marker. `body` is the marker's body; `extra` adds module fields.
    fn variant(dylink: bool, abi_body: &str, extra: &str) -> Vec<u8> {
        let source: String = SOURCE.iter().map(|byte| alloc::format!("{byte:02x}")).collect();
        let declaration = alloc::format!(
            r#"{{"version":{},"layout":{},"threadAttach":2,"cooperativeStop":3,"executionBarrier":2,"orderedWaitQueue":2,"kernelGrowth":{},"kernelCopyOnWrite":{},"initialPages":4,"maximumPages":65536,"accessProfile":"outlined","sourceSha256":"{source}","helpersSha256":"{}"}}"#,
            group::VERSION,
            group::LAYOUT,
            growth::VERSION,
            cow::VERSION,
            "b".repeat(64),
        )
        .replace('"', "\\\"");
        let dylink = if dylink { r#"(@custom "dylink.0" "")"# } else { "" };
        wat::parse_str(alloc::format!(
            r#"(module {dylink}
                (@custom "{section}" "{declaration}")
                (import "{gmodule}" "{gimport}" (memory 1 65536 shared))
                (import "{growth_module}" "{growth_import}" (func (param i32) (result i32)))
                (import "{cow_module}" "{cow_import}" (func (param i32) (result i32)))
                {extra}
                (func (export "__abi_version") (result i32) {abi_body}))"#,
            section = group::SECTION,
            gmodule = group::MODULE,
            gimport = group::IMPORT,
            growth_module = growth::MODULE,
            growth_import = growth::IMPORT,
            cow_module = cow::MODULE,
            cow_import = cow::IMPORT,
        ))
        .unwrap()
    }

    fn abi() -> String {
        alloc::format!("i32.const {}", wasm_posix_shared::ABI_VERSION)
    }

    fn digest(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    #[test]
    fn a_variant_is_admitted_through_the_window_and_answers_its_digest() {
        // Passive data four windows long, and an export section with enough
        // entries to cross windows: the scan never holds the module.
        let data = "x".repeat(4 * SCAN_WINDOW);
        let mut exports = String::new();
        for index in 0..3000 {
            exports.push_str(&alloc::format!("(func (export \"exported_function_{index:05}\"))"));
        }
        let bytes = variant(true, &abi(), &alloc::format!("(data \"{data}\") {exports}"));
        assert!(bytes.len() > 5 * SCAN_WINDOW);
        assert_eq!(admit_variant_bytes(&bytes, &SOURCE), Ok(digest(&bytes)));
        // Reads arrive in short pieces: the same answer.
        let mut reads = 0;
        let answer = admit_stream(bytes.len() as u64, &SOURCE, |buffer, offset| {
            reads += 1;
            let read = buffer.len().min(1000).min(bytes.len() - offset);
            buffer[..read].copy_from_slice(&bytes[offset..offset + read]);
            Ok(read)
        });
        assert_eq!(answer, Ok(digest(&bytes)));
        assert!(reads > bytes.len() / 1000);
    }

    #[test]
    fn a_wrapper_marker_is_followed_on_a_second_pass_over_the_same_bytes() {
        // The marker calls a function defined before it: its body has gone
        // by when the wrapper is read.
        let callee = alloc::format!("(func $real (result i32) {})", abi());
        let bytes = variant(true, "call $real", &callee);
        assert_eq!(admit_variant_bytes(&bytes, &SOURCE), Ok(digest(&bytes)));
        // A file whose last byte changes between the passes is refused.
        let mut pass = 0;
        let answer = admit_stream(bytes.len() as u64, &SOURCE, |buffer, offset| {
            if offset == 0 {
                pass += 1;
            }
            let read = buffer.len().min(bytes.len() - offset);
            buffer[..read].copy_from_slice(&bytes[offset..offset + read]);
            if pass > 1 && offset + read == bytes.len() {
                buffer[read - 1] ^= 0xff;
            }
            Ok(read)
        });
        assert_eq!(answer, Err(Errno::ENOEXEC));
    }

    #[test]
    fn the_source_digest_the_abi_and_the_marker_are_required() {
        let bytes = variant(true, &abi(), "");
        assert_eq!(admit_variant_bytes(&bytes, &[0; 32]), Err(Errno::ENOEXEC));
        let old = variant(true, "i32.const 1", "");
        assert_eq!(admit_variant_bytes(&old, &SOURCE), Err(Errno::ENOEXEC));
        let none = variant(true, "i32.const 1 drop i32.const 2 i32.const 3 i32.add", "");
        assert_eq!(admit_variant_bytes(&none, &SOURCE), Err(Errno::ENOEXEC));
        // Active data is not a grouped translation.
        let active = variant(true, &abi(), r#"(data (i32.const 0) "x")"#);
        assert_eq!(admit_variant_bytes(&active, &SOURCE), Err(Errno::ENOEXEC));
    }

    #[test]
    fn a_module_without_dylink_is_not_a_side_module_variant() {
        // A grouped program image has a layout and an ABI but no dylink.0.
        let program = variant(false, &abi(), "");
        assert_eq!(admit_variant_bytes(&program, &SOURCE), Err(Errno::ENOEXEC));
        assert!(admit_variant_bytes(&variant(true, &abi(), ""), &SOURCE).is_ok());
    }

    #[test]
    fn an_entry_larger_than_half_the_window_is_refused() {
        let long = "n".repeat(SCAN_WINDOW);
        let bytes = variant(true, &abi(), &alloc::format!("(func (export \"{long}\"))"));
        assert_eq!(admit_variant_bytes(&bytes, &SOURCE), Err(Errno::ENOEXEC));
    }

    #[test]
    fn short_files_and_read_errors_answer_without_a_trap() {
        let bytes = variant(true, &abi(), "");
        // The file ends before its size.
        let short = admit_stream(bytes.len() as u64 + 10, &SOURCE, |buffer, offset| {
            let read = buffer.len().min(bytes.len().saturating_sub(offset));
            buffer[..read].copy_from_slice(&bytes[offset..offset + read]);
            Ok(read)
        });
        assert_eq!(short, Err(Errno::ENOEXEC));
        let failing = admit_stream(bytes.len() as u64, &SOURCE, |_, _| Err(Errno::EIO));
        assert_eq!(failing, Err(Errno::EIO));
    }

    /// Rough cost of one admission of a real variant, natively:
    /// `KANDELO_VARIANT=<path> cargo test ... -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn time_a_real_variant() {
        extern crate std;
        let path = std::env::var("KANDELO_VARIANT").unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let layout = wasm_artifact::grouped_memory::read_layout(&bytes).unwrap();
        let started = std::time::Instant::now();
        let rounds = 10;
        for _ in 0..rounds {
            admit_variant_bytes(&bytes, &layout.source_sha256).unwrap();
        }
        std::println!(
            "{path}: {} bytes, {:?} per admission",
            bytes.len(),
            started.elapsed() / rounds
        );
    }

    #[test]
    fn bytes_that_are_not_a_grouped_translation_are_refused() {
        // A plain (ordinary) module: no grouped declaration.
        let plain = [0u8, b'a', b's', b'm', 1, 0, 0, 0];
        assert_eq!(admit_variant_bytes(&plain, &[0; 32]), Err(Errno::ENOEXEC));
    }
}
