//! Read-only ZIP archive reader. Ported from host/src/vfs/zip.ts.
//! no_std + alloc. Parses ZIP central-directory metadata and extracts
//! member bytes; DEFLATE members (method 8) are raw-inflated via
//! `miniz_oxide`.

use wasm_posix_shared::Errno;

/// End Of Central Directory record signature ("PK\x05\x06" LE).
const EOCD_SIG: u32 = 0x0605_4b50;
/// Minimum size of an EOCD record (fixed fields, zero-length comment).
const EOCD_MIN: usize = 22;
/// Maximum span to search backward for the EOCD: the fixed record plus the
/// largest possible trailing comment (64 KiB - 1).
const EOCD_MAX_SEARCH: usize = 65557;

/// Central directory file header signature ("PK\x01\x02" LE).
const CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
/// Fixed-size portion of a central directory file header, before the
/// variable-length name/extra/comment fields.
const CENTRAL_DIR_FIXED_SIZE: usize = 46;
/// General-purpose bit flag 3: a trailing data descriptor follows the file
/// data instead of the central directory carrying authoritative sizes.
const GPFLAG_DATA_DESCRIPTOR: u16 = 0x0008;
/// Zip64 "look elsewhere" sentinel value for 32-bit size/offset fields.
const ZIP64_SENTINEL: u32 = 0xFFFF_FFFF;

/// Supported compression methods: stored (0) and deflate (8).
const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

/// Local file header signature ("PK\x03\x04" LE).
const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
/// Fixed-size portion of a local file header, before the variable-length
/// name/extra fields.
const LOCAL_HEADER_FIXED_SIZE: usize = 30;

/// A single member parsed from a ZIP central directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    /// Exact member-name bytes from the central directory (strict UTF-8,
    /// round-trip verified).
    pub name: alloc::vec::Vec<u8>,
    /// High byte of `version made by`: the creator OS (3 == Unix).
    pub creator_os: u8,
    pub method: u16,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub external_attrs: u32,
    pub local_offset: u32,
}

/// Bounds-checked little-endian u16 read.
fn r16(b: &[u8], off: usize) -> Option<u16> {
    let e = off.checked_add(2)?;
    if e > b.len() { return None; }
    Some(u16::from_le_bytes([b[off], b[off + 1]]))
}

/// Bounds-checked little-endian u32 read.
fn r32(b: &[u8], off: usize) -> Option<u32> {
    let e = off.checked_add(4)?;
    if e > b.len() { return None; }
    Some(u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]))
}

/// Locate the End Of Central Directory record by scanning backward from
/// `len - EOCD_MIN` down to `max(0, len - EOCD_MAX_SEARCH)` for `EOCD_SIG`.
///
/// Mirrors `findEOCD` in `host/src/vfs/zip.ts`.
pub fn find_eocd(data: &[u8]) -> Result<usize, Errno> {
    if data.len() < EOCD_MIN {
        return Err(Errno::EINVAL);
    }
    let search_start = data.len().saturating_sub(EOCD_MAX_SEARCH);
    let mut i = data.len() - EOCD_MIN;
    loop {
        if r32(data, i) == Some(EOCD_SIG) {
            return Ok(i);
        }
        if i == search_start {
            break;
        }
        i -= 1;
    }
    Err(Errno::EINVAL)
}

/// Walk the central directory and return every member entry.
///
/// Mirrors `parseZipCentralDirectory` in `host/src/vfs/zip.ts`.
pub fn read_central_directory(data: &[u8]) -> Result<alloc::vec::Vec<ZipEntry>, Errno> {
    use alloc::string::String;
    use alloc::vec::Vec;

    let eocd_offset = find_eocd(data)?;
    let entry_count = r16(data, eocd_offset + 10).ok_or(Errno::EINVAL)?;
    let cd_offset = r32(data, eocd_offset + 16).ok_or(Errno::EINVAL)?;

    let mut entries = Vec::with_capacity(entry_count as usize);
    let mut offset = usize::try_from(cd_offset).map_err(|_| Errno::EINVAL)?;

    for _ in 0..entry_count {
        if r32(data, offset) != Some(CENTRAL_DIR_SIG) {
            return Err(Errno::EINVAL);
        }

        // `offset` is bumped by `checked_add` at the bottom of the loop and
        // re-validated against `data.len()`, so these field offsets cannot
        // practically overflow `usize`. Route them through `checked_add`
        // anyway rather than relying on that invariant implicitly.
        let field = |d: usize| offset.checked_add(d).ok_or(Errno::EINVAL);
        let version_made_by = r16(data, field(4)?).ok_or(Errno::EINVAL)?;
        let gpflag = r16(data, field(8)?).ok_or(Errno::EINVAL)?;
        let method = r16(data, field(10)?).ok_or(Errno::EINVAL)?;
        let compressed_size = r32(data, field(20)?).ok_or(Errno::EINVAL)?;
        let uncompressed_size = r32(data, field(24)?).ok_or(Errno::EINVAL)?;
        let name_len = r16(data, field(28)?).ok_or(Errno::EINVAL)? as usize;
        let extra_len = r16(data, field(30)?).ok_or(Errno::EINVAL)? as usize;
        let comment_len = r16(data, field(32)?).ok_or(Errno::EINVAL)? as usize;
        let external_attrs = r32(data, field(38)?).ok_or(Errno::EINVAL)?;
        let local_offset = r32(data, field(42)?).ok_or(Errno::EINVAL)?;

        if gpflag & GPFLAG_DATA_DESCRIPTOR != 0 {
            return Err(Errno::EINVAL);
        }
        if method != METHOD_STORE && method != METHOD_DEFLATE {
            return Err(Errno::EINVAL);
        }
        if compressed_size == ZIP64_SENTINEL
            || uncompressed_size == ZIP64_SENTINEL
            || local_offset == ZIP64_SENTINEL
        {
            return Err(Errno::EINVAL);
        }

        let name_start = offset.checked_add(CENTRAL_DIR_FIXED_SIZE).ok_or(Errno::EINVAL)?;
        let name_end = name_start.checked_add(name_len).ok_or(Errno::EINVAL)?;
        if name_end > data.len() {
            return Err(Errno::EINVAL);
        }
        let name_bytes = &data[name_start..name_end];
        let name_str = core::str::from_utf8(name_bytes).map_err(|_| Errno::EINVAL)?;
        if String::from(name_str).into_bytes() != name_bytes {
            return Err(Errno::EINVAL);
        }

        entries.push(ZipEntry {
            name: name_bytes.to_vec(),
            creator_os: (version_made_by >> 8) as u8,
            method,
            compressed_size,
            uncompressed_size,
            external_attrs,
            local_offset,
        });

        let advance = CENTRAL_DIR_FIXED_SIZE
            .checked_add(name_len)
            .and_then(|v| v.checked_add(extra_len))
            .and_then(|v| v.checked_add(comment_len))
            .ok_or(Errno::EINVAL)?;
        offset = offset.checked_add(advance).ok_or(Errno::EINVAL)?;
        if offset > data.len() {
            return Err(Errno::EINVAL);
        }
    }

    Ok(entries)
}

/// Compute the `[start, end)` byte range of a member's compressed data
/// within `data`, by reading the member's local file header (not the
/// central directory's variable-length fields, which can differ from the
/// local header's).
///
/// Re-validates the local header's method and filename against the central
/// directory entry, mirroring `zipCompressedData` in `host/src/vfs/zip.ts`.
fn member_data_range(data: &[u8], e: &ZipEntry) -> Result<(usize, usize), Errno> {
    let local_offset = usize::try_from(e.local_offset).map_err(|_| Errno::EINVAL)?;

    if r32(data, local_offset) != Some(LOCAL_FILE_HEADER_SIG) {
        return Err(Errno::EINVAL);
    }

    // Same rationale as `read_central_directory`: `local_offset` is
    // attacker-controlled (it comes straight from the central directory's
    // `local_offset` field), so route its field offsets through
    // `checked_add` instead of relying on plain `+` not wrapping.
    let field = |d: usize| local_offset.checked_add(d).ok_or(Errno::EINVAL);
    let local_method = r16(data, field(8)?).ok_or(Errno::EINVAL)?;
    let local_name_len = r16(data, field(26)?).ok_or(Errno::EINVAL)? as usize;
    let local_extra_len = r16(data, field(28)?).ok_or(Errno::EINVAL)? as usize;

    let name_start = local_offset
        .checked_add(LOCAL_HEADER_FIXED_SIZE)
        .ok_or(Errno::EINVAL)?;
    let name_end = name_start.checked_add(local_name_len).ok_or(Errno::EINVAL)?;
    if name_end > data.len() {
        return Err(Errno::EINVAL);
    }

    let start = name_end.checked_add(local_extra_len).ok_or(Errno::EINVAL)?;
    let compressed_size = usize::try_from(e.compressed_size).map_err(|_| Errno::EINVAL)?;
    let end = start.checked_add(compressed_size).ok_or(Errno::EINVAL)?;
    if end > data.len() {
        return Err(Errno::EINVAL);
    }

    if local_method != e.method || &data[name_start..name_end] != e.name.as_slice() {
        return Err(Errno::EINVAL);
    }

    Ok((start, end))
}

/// Extract and (for stored members) copy out a single member's decompressed
/// bytes.
///
/// Mirrors `extractZipEntry`/`extractZipEntryBounded` in
/// `host/src/vfs/zip.ts`. Method 0 (stored) copies the raw compressed range
/// verbatim. Method 8 (deflate) raw-inflates via `miniz_oxide` and requires
/// the decompressed length to match the declared `uncompressed_size`.
///
/// `ENOMEM` when the member does not fit in memory. WHY the output is
/// reserved up front with a fallible reservation: a member can be tens of
/// megabytes (a grouped program's SDK image), and in the kernel an
/// infallible allocation that cannot be served panics, which traps the whole
/// kernel instance. The declared size is the most this may produce, so one
/// fallible reservation of it is the whole allocation.
pub fn extract(data: &[u8], e: &ZipEntry) -> Result<alloc::vec::Vec<u8>, Errno> {
    let (start, end) = member_data_range(data, e)?;
    let expected = usize::try_from(e.uncompressed_size).map_err(|_| Errno::EIO)?;

    match e.method {
        METHOD_STORE => {
            if e.compressed_size != e.uncompressed_size {
                return Err(Errno::EINVAL);
            }
            let mut out = alloc::vec::Vec::new();
            out.try_reserve_exact(expected).map_err(|_| Errno::ENOMEM)?;
            out.extend_from_slice(&data[start..end]);
            Ok(out)
        }
        METHOD_DEFLATE => {
            let mut out = alloc::vec::Vec::new();
            out.try_reserve_exact(expected).map_err(|_| Errno::ENOMEM)?;
            out.resize(expected, 0);
            // ZIP method 8 is raw DEFLATE (no zlib/gzip wrapper), so
            // `zlib_header` is false, matching fflate's `inflateSync` used by
            // `extractZipEntryBounded` (host/src/vfs/zip.ts:224-267). The
            // output slice is exactly the declared size: a stream that would
            // write more stops with `HasMoreOutput`, mirroring the bounded JS
            // path's rejection of output beyond the declared size, and one
            // that ends short is caught by the length check.
            let written = miniz_oxide::inflate::decompress_slice_iter_to_slice(
                &mut out,
                core::iter::once(&data[start..end]),
                false,
                true,
            )
            .map_err(|_| Errno::EIO)?;
            if written != expected {
                return Err(Errno::EIO);
            }
            Ok(out)
        }
        _ => Err(Errno::EINVAL),
    }
}

/// Mode bits shared with `host/src/generated/abi.ts` `FILE_MODES`.
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

/// A classified ZIP member: the VFS node kind it derives, plus a portable
/// mode that is normalized away from producer- and host-specific bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZipNode {
    Dir { mode: u32 },
    Symlink { target: alloc::vec::Vec<u8>, mode: u32 },
    Regular { bytes: alloc::vec::Vec<u8>, mode: u32 },
}

/// Classify a central directory entry into a VFS node kind and derive its
/// path and portable mode.
///
/// Mirrors the entry classification of the TypeScript package deferred-tree
/// reader this replaced (since deleted):
/// - a directory is identified by `name` ending in `/`; the ZIP's own
///   Unix file-type bits (when present) must agree, or the entry is
///   rejected rather than silently reclassified.
/// - `file_type` is read from the high 16 bits of `external_attrs` only
///   when `creator_os == 3` (Unix); other creators carry no reliable file
///   type, so `file_type` is treated as unknown (0) for them.
/// - only `file_type` values of 0 (unknown), `S_IFREG`, `S_IFDIR`, or
///   `S_IFLNK` are accepted; anything else is a platform-visible EINVAL,
///   not a silently-dropped entry.
/// - directories and symlinks get fixed portable modes (0o755, 0o777);
///   regular files keep the producer's executable bit but otherwise
///   normalize to 0o755/0o644, since producer umasks and host-specific
///   permission bits are not part of the package contract.
/// - a directory's path is returned with its trailing `/` stripped,
///   matching the host's `sourcePath`/`vfsPath` derivation.
pub fn derive_entry(data: &[u8], e: &ZipEntry) -> Result<(alloc::vec::Vec<u8>, ZipNode), Errno> {
    use alloc::string::String;

    let is_dir = e.name.ends_with(b"/");
    let st_mode = if e.creator_os == 3 { (e.external_attrs >> 16) & 0xffff } else { 0 };
    let file_type = st_mode & S_IFMT;

    if file_type != 0 && file_type != S_IFREG && file_type != S_IFDIR && file_type != S_IFLNK {
        return Err(Errno::EINVAL);
    }

    if is_dir {
        if (file_type != 0 && file_type != S_IFDIR) || e.uncompressed_size != 0 {
            return Err(Errno::EINVAL);
        }
        // Validate the local header (e.g. a bad local_offset) before
        // discarding the empty result, mirroring `deriveEntry`'s
        // `extractZipEntryBounded(archiveBytes, entry, 0)` call.
        member_data_range(data, e)?;
        let path = e.name[..e.name.len() - 1].to_vec();
        return Ok((path, ZipNode::Dir { mode: 0o755 }));
    }

    if file_type == S_IFLNK {
        let target = extract(data, e)?;
        if target.is_empty() || target.contains(&0) {
            return Err(Errno::EINVAL);
        }
        let target_str = core::str::from_utf8(&target).map_err(|_| Errno::EINVAL)?;
        if String::from(target_str).into_bytes() != target {
            return Err(Errno::EINVAL);
        }
        return Ok((e.name.clone(), ZipNode::Symlink { target, mode: 0o777 }));
    }

    if file_type != 0 && file_type != S_IFREG {
        return Err(Errno::EINVAL);
    }

    let bytes = extract(data, e)?;
    let mode = if st_mode & 0o111 != 0 { 0o755 } else { 0o644 };
    Ok((e.name.clone(), ZipNode::Regular { bytes, mode }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    const TINY_ZIP: &[u8] = include_bytes!("testdata/tiny.zip");

    #[test]
    fn find_eocd_locates_signature() {
        let off = find_eocd(TINY_ZIP).expect("EOCD should be found in tiny.zip");
        assert_eq!(r32(TINY_ZIP, off), Some(EOCD_SIG));
    }

    #[test]
    fn find_eocd_rejects_corrupted_signature() {
        let mut corrupted: Vec<u8> = TINY_ZIP.to_vec();
        let off = find_eocd(TINY_ZIP).expect("EOCD should be found in tiny.zip");
        // Flip a byte of the signature so it no longer matches.
        corrupted[off] ^= 0xff;
        assert_eq!(find_eocd(&corrupted), Err(Errno::EINVAL));
    }

    #[test]
    fn find_eocd_rejects_too_short_input() {
        assert_eq!(find_eocd(&[0u8; 10]), Err(Errno::EINVAL));
    }

    #[test]
    fn r16_and_r32_are_bounds_checked() {
        let buf = [0x01, 0x02, 0x03, 0x04];
        assert_eq!(r16(&buf, 0), Some(0x0201));
        assert_eq!(r16(&buf, 3), None);
        assert_eq!(r32(&buf, 0), Some(0x0403_0201));
        assert_eq!(r32(&buf, 1), None);
    }

    fn find_entry<'a>(entries: &'a [ZipEntry], name: &str) -> &'a ZipEntry {
        entries
            .iter()
            .find(|e| e.name == name.as_bytes())
            .unwrap_or_else(|| panic!("entry {name:?} not found"))
    }

    #[test]
    fn read_central_directory_returns_tiny_zip_entries() {
        let entries = read_central_directory(TINY_ZIP)
            .expect("tiny.zip central directory should parse");

        // bin/, bin/big.txt, bin/link, etc/, etc/small.txt
        assert_eq!(entries.len(), 5);
        for entry in &entries {
            assert_eq!(entry.creator_os, 3, "all tiny.zip members are Unix-created");
        }

        let small = find_entry(&entries, "etc/small.txt");
        assert_eq!(small.method, METHOD_STORE);
        assert_eq!(small.compressed_size, 6);
        assert_eq!(small.uncompressed_size, 6);

        let big = find_entry(&entries, "bin/big.txt");
        assert_eq!(big.method, METHOD_DEFLATE);
        assert_eq!(big.compressed_size, 22);
        assert_eq!(big.uncompressed_size, 4096);

        let link = find_entry(&entries, "bin/link");
        assert_eq!(link.method, METHOD_STORE);
        assert_eq!(link.compressed_size, 7);
        assert_eq!(link.uncompressed_size, 7);
        // 0120777 (symlink, rwxrwxrwx) packed into the high 16 bits.
        assert_eq!((link.external_attrs >> 16) & 0xffff, 0o120777);
    }

    #[test]
    fn extract_returns_stored_member_bytes() {
        let entries = read_central_directory(TINY_ZIP)
            .expect("tiny.zip central directory should parse");
        let small = find_entry(&entries, "etc/small.txt");

        let data = extract(TINY_ZIP, small).expect("stored member should extract");
        assert_eq!(data, b"hello\n".to_vec());
    }

    #[test]
    fn extract_returns_deflated_member_bytes() {
        let entries = read_central_directory(TINY_ZIP)
            .expect("tiny.zip central directory should parse");
        let big = find_entry(&entries, "bin/big.txt");

        let data = extract(TINY_ZIP, big).expect("deflated member should extract");
        assert_eq!(data.len(), 4096);
        assert!(data.iter().all(|&b| b == b'a'));
    }

    #[test]
    fn derive_entry_classifies_tiny_zip_members() {
        let entries = read_central_directory(TINY_ZIP)
            .expect("tiny.zip central directory should parse");

        let dir = find_entry(&entries, "bin/");
        let (path, node) = derive_entry(TINY_ZIP, dir).expect("directory should classify");
        assert_eq!(path, b"bin".to_vec());
        assert_eq!(node, ZipNode::Dir { mode: 0o755 });

        let link = find_entry(&entries, "bin/link");
        let (path, node) = derive_entry(TINY_ZIP, link).expect("symlink should classify");
        assert_eq!(path, b"bin/link".to_vec());
        assert_eq!(
            node,
            ZipNode::Symlink { target: b"big.txt".to_vec(), mode: 0o777 }
        );

        let big = find_entry(&entries, "bin/big.txt");
        let (path, node) = derive_entry(TINY_ZIP, big).expect("executable file should classify");
        assert_eq!(path, b"bin/big.txt".to_vec());
        match node {
            ZipNode::Regular { bytes, mode } => {
                assert_eq!(bytes.len(), 4096);
                assert!(bytes.iter().all(|&b| b == b'a'));
                assert_eq!(mode, 0o755);
            }
            other => panic!("expected Regular, got {other:?}"),
        }

        let small = find_entry(&entries, "etc/small.txt");
        let (path, node) = derive_entry(TINY_ZIP, small).expect("plain file should classify");
        assert_eq!(path, b"etc/small.txt".to_vec());
        assert_eq!(
            node,
            ZipNode::Regular { bytes: b"hello\n".to_vec(), mode: 0o644 }
        );
    }

    // -- Untrusted-input hardening: negative tests -------------------------
    //
    // Each test below feeds a corrupted or hand-crafted archive through the
    // read path and asserts `Err`, not a panic. `TINY_ZIP` structure offsets
    // (EOCD -> `cd_offset`, then fixed central-header fields) are located
    // dynamically via the module's own bounds-checked readers rather than
    // hardcoded magic numbers, so these tests stay correct if the fixture
    // ever changes.

    #[test]
    fn truncated_buffer_is_rejected_without_panic() {
        let truncated = &TINY_ZIP[..10];
        assert_eq!(find_eocd(truncated), Err(Errno::EINVAL));
        assert_eq!(read_central_directory(truncated), Err(Errno::EINVAL));
    }

    #[test]
    fn read_central_directory_rejects_unsupported_method() {
        let eocd_off = find_eocd(TINY_ZIP).expect("EOCD should be found in tiny.zip");
        let cd_off = r32(TINY_ZIP, eocd_off + 16).expect("cd offset field") as usize;

        let mut corrupted: Vec<u8> = TINY_ZIP.to_vec();
        // `method` is a u16 at central-header offset +10.
        let patched = 99u16.to_le_bytes();
        corrupted[cd_off + 10] = patched[0];
        corrupted[cd_off + 11] = patched[1];

        assert_eq!(read_central_directory(&corrupted), Err(Errno::EINVAL));
    }

    #[test]
    fn read_central_directory_rejects_data_descriptor_flag() {
        let eocd_off = find_eocd(TINY_ZIP).expect("EOCD should be found in tiny.zip");
        let cd_off = r32(TINY_ZIP, eocd_off + 16).expect("cd offset field") as usize;

        let mut corrupted: Vec<u8> = TINY_ZIP.to_vec();
        // `gpflag` is a u16 at central-header offset +8.
        let gpflag = r16(&corrupted, cd_off + 8).expect("gpflag field");
        let patched = (gpflag | GPFLAG_DATA_DESCRIPTOR).to_le_bytes();
        corrupted[cd_off + 8] = patched[0];
        corrupted[cd_off + 9] = patched[1];

        assert_eq!(read_central_directory(&corrupted), Err(Errno::EINVAL));
    }

    #[test]
    fn extract_rejects_local_offset_past_eof() {
        let eocd_off = find_eocd(TINY_ZIP).expect("EOCD should be found in tiny.zip");
        let cd_off = r32(TINY_ZIP, eocd_off + 16).expect("cd offset field") as usize;

        let mut corrupted: Vec<u8> = TINY_ZIP.to_vec();
        // `local_offset` is a u32 at central-header offset +42. Push it well
        // past EOF while staying clear of the zip64 "look elsewhere"
        // sentinel (0xFFFF_FFFF), which is rejected earlier in the central
        // directory walk and would not exercise `member_data_range`.
        let huge = (corrupted.len() as u32).saturating_add(10_000);
        assert_ne!(huge, ZIP64_SENTINEL);
        let patched = huge.to_le_bytes();
        corrupted[cd_off + 42] = patched[0];
        corrupted[cd_off + 43] = patched[1];
        corrupted[cd_off + 44] = patched[2];
        corrupted[cd_off + 45] = patched[3];

        let entries = read_central_directory(&corrupted)
            .expect("central directory should still parse with an out-of-range local offset");
        let entry = &entries[0];
        assert_eq!(entry.local_offset, huge);
        assert_eq!(extract(&corrupted, entry), Err(Errno::EINVAL));
    }

    #[test]
    fn extract_rejects_corrupt_deflate_stream_without_panic() {
        let entries = read_central_directory(TINY_ZIP)
            .expect("tiny.zip central directory should parse");
        let big = find_entry(&entries, "bin/big.txt");

        let mut corrupted: Vec<u8> = TINY_ZIP.to_vec();
        let (start, end) =
            member_data_range(&corrupted, big).expect("local header should parse");
        assert!(end > start);
        corrupted[start] ^= 0xff;

        assert_eq!(extract(&corrupted, big), Err(Errno::EIO));
    }

    #[test]
    fn read_central_directory_rejects_non_utf8_name() {
        let eocd_off = find_eocd(TINY_ZIP).expect("EOCD should be found in tiny.zip");
        let cd_off = r32(TINY_ZIP, eocd_off + 16).expect("cd offset field") as usize;

        let mut corrupted: Vec<u8> = TINY_ZIP.to_vec();
        let name_start = cd_off + CENTRAL_DIR_FIXED_SIZE;
        corrupted[name_start] = 0xFF;

        assert_eq!(read_central_directory(&corrupted), Err(Errno::EINVAL));
    }

    // -- Real-archive integration -------------------------------------
    //
    // Cross-checks the reader against the real `man.zip` package archive
    // (an Info-ZIP archive whose `bin/mandoc` is a multi-block DEFLATE member), when it is
    // present in the local build-output tree. `std` is available here
    // because this test module only ever compiles for the host test
    // target, never for the `no_std` wasm32/wasm64 targets. Skips cleanly
    // (rather than failing) when the archive hasn't been produced by a
    // local package build.

    /// Count the blocks of a raw DEFLATE stream (RFC 1951) by walking it.
    ///
    /// Test-only, and deliberately independent of `miniz_oxide`: the point is
    /// to establish a property of the INPUT (how many blocks it has) that the
    /// inflater under test is then checked against, so it must not ask the
    /// inflater. A minimal canonical-Huffman walker in the style of zlib's
    /// `puff.c`; returns `None` on any malformed stream.
    fn deflate_block_count(stream: &[u8]) -> Option<usize> {
        struct Bits<'a> {
            data: &'a [u8],
            pos: usize,
            bit: u32,
            nbits: u32,
        }
        impl Bits<'_> {
            fn need(&mut self, n: u32) -> Option<u32> {
                while self.nbits < n {
                    let byte = *self.data.get(self.pos)? as u32;
                    self.pos += 1;
                    self.bit |= byte << self.nbits;
                    self.nbits += 8;
                }
                let v = self.bit & ((1u32 << n) - 1);
                self.bit >>= n;
                self.nbits -= n;
                Some(v)
            }
        }
        struct Huff {
            count: [u16; 16],
            symbol: Vec<u16>,
        }
        fn build(lengths: &[u8]) -> Huff {
            let mut count = [0u16; 16];
            for &l in lengths {
                count[l as usize] += 1;
            }
            count[0] = 0;
            let mut offs = [0u16; 16];
            for i in 1..16 {
                offs[i] = offs[i - 1] + count[i - 1];
            }
            let mut symbol = vec![0u16; lengths.len()];
            for (sym, &l) in lengths.iter().enumerate() {
                if l != 0 {
                    symbol[offs[l as usize] as usize] = sym as u16;
                    offs[l as usize] += 1;
                }
            }
            Huff { count, symbol }
        }
        fn decode(b: &mut Bits, h: &Huff) -> Option<u16> {
            let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
            for len in 1..16 {
                code |= b.need(1)? as i32;
                let count = h.count[len] as i32;
                if code - count < first {
                    return h.symbol.get((index + (code - first)) as usize).copied();
                }
                index += count;
                first += count;
                first <<= 1;
                code <<= 1;
            }
            None
        }
        const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3,
            4, 4, 4, 4, 5, 5, 5, 5, 0];
        const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8,
            9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
        let mut b = Bits { data: stream, pos: 0, bit: 0, nbits: 0 };
        let mut blocks = 0usize;
        loop {
            let last = b.need(1)?;
            let kind = b.need(2)?;
            blocks += 1;
            match kind {
                0 => {
                    b.bit = 0;
                    b.nbits = 0;
                    let len = b.need(16)? as usize;
                    let _nlen = b.need(16)?;
                    b.pos = b.pos.checked_add(len)?;
                    if b.pos > stream.len() {
                        return None;
                    }
                }
                1 | 2 => {
                    let (lit, dist) = if kind == 1 {
                        let mut l = [0u8; 288];
                        l[..144].fill(8);
                        l[144..256].fill(9);
                        l[256..280].fill(7);
                        l[280..].fill(8);
                        (build(&l), build(&[5u8; 30]))
                    } else {
                        let nlen = b.need(5)? as usize + 257;
                        let ndist = b.need(5)? as usize + 1;
                        let ncode = b.need(4)? as usize + 4;
                        const ORDER: [usize; 19] =
                            [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                        let mut cl = [0u8; 19];
                        for &i in ORDER.iter().take(ncode) {
                            cl[i] = b.need(3)? as u8;
                        }
                        let clh = build(&cl);
                        let mut lengths = vec![0u8; nlen + ndist];
                        let mut i = 0;
                        while i < nlen + ndist {
                            let sym = decode(&mut b, &clh)?;
                            let (val, rep) = match sym {
                                0..=15 => (sym as u8, 1),
                                16 => (*lengths.get(i.checked_sub(1)?)?, 3 + b.need(2)? as usize),
                                17 => (0, 3 + b.need(3)? as usize),
                                18 => (0, 11 + b.need(7)? as usize),
                                _ => return None,
                            };
                            if i + rep > nlen + ndist {
                                return None;
                            }
                            lengths[i..i + rep].fill(val);
                            i += rep;
                        }
                        (build(&lengths[..nlen]), build(&lengths[nlen..]))
                    };
                    loop {
                        let sym = decode(&mut b, &lit)? as usize;
                        if sym < 256 {
                            continue;
                        }
                        if sym == 256 {
                            break;
                        }
                        let li = sym - 257;
                        b.need(*LEXT.get(li)? as u32)?;
                        let ds = decode(&mut b, &dist)? as usize;
                        b.need(*DEXT.get(ds)? as u32)?;
                    }
                }
                _ => return None,
            }
            if last == 1 {
                return Some(blocks);
            }
        }
    }

    #[test]
    fn deflate_block_count_walks_single_and_multi_block_streams() {
        // One fixed-Huffman block.
        let one = miniz_oxide::deflate::compress_to_vec(b"hello hello hello", 6);
        assert_eq!(deflate_block_count(&one), Some(1));
        // Enough incompressible-ish data that the encoder must split blocks.
        let mut seed = 0x1234_5678u32;
        let big: Vec<u8> = (0..400_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed % 23) as u8 + b'a'
            })
            .collect();
        let many = miniz_oxide::deflate::compress_to_vec(&big, 6);
        assert!(deflate_block_count(&many).unwrap() > 1);
        assert_eq!(deflate_block_count(&many[..many.len() / 2]), None);
    }

    #[test]
    fn real_man_zip_cross_checks_members() {
        let path = "../../local-binaries/source-only-v1/programs/wasm32/man.zip";
        let true = std::path::Path::new(path).exists() else {
            println!("skipping real_man_zip_cross_checks_members: {path} not found");
            return;
        };

        let data = std::fs::read(path).expect("man.zip should be readable");
        let entries =
            read_central_directory(&data).expect("man.zip central directory should parse");

        let man = find_entry(&entries, "bin/man");
        let (path_out, node) = derive_entry(&data, man).expect("bin/man should classify");
        assert_eq!(path_out, b"bin/man".to_vec());
        match node {
            ZipNode::Symlink { target, .. } => assert_eq!(target, b"mandoc".to_vec()),
            other => panic!("expected Symlink for bin/man, got {other:?}"),
        }

        let mandoc = find_entry(&entries, "bin/mandoc");
        assert_eq!(mandoc.method, METHOD_DEFLATE, "bin/mandoc should be a deflate member");
        let (path_out, node) = derive_entry(&data, mandoc).expect("bin/mandoc should classify");
        assert_eq!(path_out, b"bin/mandoc".to_vec());
        match node {
            // Check the inflated length against the archive's OWN recorded
            // uncompressed size, not against a pasted constant. `mandoc` is a
            // locally built artifact, so its exact byte count moves whenever
            // the toolchain rebuilds it -- a constant here fails on a correct
            // reader and says nothing about the reader at all. The central
            // directory carries the truth this test is actually for.
            ZipNode::Regular { bytes, .. } => {
                assert_eq!(
                    bytes.len(),
                    mandoc.uncompressed_size as usize,
                    "inflated length must match the central directory's uncompressed_size",
                );
                // Keep the property the test exists to exercise: a member
                // whose stream spans multiple DEFLATE blocks. Counted from
                // the stream itself, not inferred from a byte size: mandoc's
                // size moves with every toolchain rebuild (it fell under the
                // old 1 MiB proxy when main's build changes merged), while the
                // block count is the thing the inflater must get right.
                let (start, end) = member_data_range(&data, mandoc)
                    .expect("bin/mandoc data range");
                let blocks = deflate_block_count(&data[start..end])
                    .expect("bin/mandoc should be a well-formed DEFLATE stream");
                assert!(
                    blocks > 1,
                    "bin/mandoc's DEFLATE stream has {blocks} block(s); this test's purpose \
                     is to exercise multi-block DEFLATE",
                );
            }
            other => panic!("expected Regular for bin/mandoc, got {other:?}"),
        }

        let man_conf = find_entry(&entries, "etc/man.conf");
        assert_eq!(man_conf.method, METHOD_STORE, "etc/man.conf should be a stored member");
        let (path_out, node) = derive_entry(&data, man_conf).expect("etc/man.conf should classify");
        assert_eq!(path_out, b"etc/man.conf".to_vec());
        match node {
            ZipNode::Regular { bytes, .. } => assert_eq!(
                bytes.len(),
                man_conf.uncompressed_size as usize,
                "stored length must match the central directory's uncompressed_size",
            ),
            other => panic!("expected Regular for etc/man.conf, got {other:?}"),
        }
    }
}
