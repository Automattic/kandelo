pub(super) struct Checksum(u32);

impl Checksum {
    pub(super) fn new() -> Self {
        Self(u32::MAX)
    }

    pub(super) fn update(&mut self, bytes: impl AsRef<[u8]>) {
        // Verified image reads check every block, so share the table-driven
        // routine KIFS v3 uses instead of a byte loop.
        self.0 = crate::crc32c::update(self.0, bytes.as_ref());
    }

    pub(super) fn finalize(self) -> [u8; 32] {
        let mut digest = [0; 32];
        digest[..4].copy_from_slice(&(!self.0).to_le_bytes());
        digest
    }
}
