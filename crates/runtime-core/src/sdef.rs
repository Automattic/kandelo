//! Deferred files: limits and digests.
//!
//! A deferred file is one the image describes but does not contain. The image
//! records how big it is, where its bytes are and what they must hash to, and
//! the kernel fetches them on demand. `kifs_v3::deferred` has the records.
use wasm_posix_shared::Errno;

/// A fetch description. Far past any real one, and there so that a corrupt
/// length cannot make the kernel allocate. The next two are for that as well.
pub const MAX_PAYLOAD_LEN: u32 = 64 * 1024;
/// A member path inside an archive: `PATH_MAX`.
pub const MAX_SOURCE_PATH_LEN: u32 = 4096;
/// A fetch address. No real one approaches four kilobytes.
pub const MAX_URI_LEN: u32 = 4096;
/// The length of the digest a deferred file or an archive carries: SHA-256.
///
/// Fixed rather than length-prefixed on purpose. A variable-length digest field
/// would mean the kernel choosing an algorithm from the bytes it was handed,
/// and "which hash does this image want" is not a question an untrusted image
/// gets to answer.
pub const DIGEST_LEN: usize = 32;
/// An all-zero digest means the producer declared none.
///
/// A sentinel rather than a presence flag because it costs nothing and adds no
/// attack surface: whoever can set this field to zero can equally set it to the
/// hash of bytes they chose, so an image that wants no verification can always
/// have none. The sentinel only has to be distinguishable from a real digest,
/// and a SHA-256 of all zeroes will not be observed.
pub const DIGEST_NONE: [u8; DIGEST_LEN] = [0u8; DIGEST_LEN];
/// The SHA-256 of `bytes`, in the form a record's `digest` field holds.
pub fn digest_of(bytes: &[u8]) -> [u8; DIGEST_LEN] {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut digest = [0u8; DIGEST_LEN];
    digest.copy_from_slice(&out);
    digest
}

/// Whether `bytes` may be accepted for a record declaring `expected`.
///
/// [`DIGEST_NONE`] accepts anything, because the producer declared nothing to
/// check against. That is deliberately a decision this function makes ONCE
/// rather than one every caller re-derives: "no digest declared" and "digest
/// matched" must reach a caller as the same answer, or the caller acquires a
/// third branch it will eventually get wrong in the permissive direction.
///
/// Whether an image is ALLOWED to declare nothing is a different question, and
/// not this function's — it belongs to whoever decides an image may be loaded.
pub fn digest_accepts(expected: &[u8; DIGEST_LEN], bytes: &[u8]) -> bool {
    *expected == DIGEST_NONE || digest_of(bytes) == *expected
}

/// Take a caller-supplied digest: empty (the producer declared none) or
/// exactly [`DIGEST_LEN`] bytes. Any other length is a caller bug — a
/// truncated or over-long hash is not a hash — and is refused rather than
/// padded, because a padded digest would verify against nothing and look like
/// a declared one.
pub fn digest_from(digest: &[u8]) -> Result<[u8; DIGEST_LEN], Errno> {
    if digest.is_empty() {
        return Ok(DIGEST_NONE);
    }
    if digest.len() != DIGEST_LEN {
        return Err(Errno::EINVAL);
    }
    let mut out = [0u8; DIGEST_LEN];
    out.copy_from_slice(digest);
    Ok(out)
}
