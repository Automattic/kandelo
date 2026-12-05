use super::IntegrityPolicy;
use sha2::{Digest, Sha256};

pub(super) enum Checksum {
    Crc32c(u32),
    Sha256(Sha256),
}

impl Checksum {
    pub(super) fn new(policy: IntegrityPolicy) -> Self {
        match policy {
            IntegrityPolicy::Crc32c => Self::Crc32c(u32::MAX),
            IntegrityPolicy::Sha256 => Self::Sha256(Sha256::new()),
        }
    }

    pub(super) fn update(&mut self, bytes: impl AsRef<[u8]>) {
        let bytes = bytes.as_ref();
        match self {
            // Verified image reads check every block, so share the
            // table-driven routine KIFS v3 uses instead of a byte loop.
            Self::Crc32c(state) => *state = crate::crc32c::update(*state, bytes),
            Self::Sha256(state) => state.update(bytes),
        }
    }

    pub(super) fn finalize(self) -> [u8; 32] {
        match self {
            Self::Crc32c(state) => {
                let mut digest = [0; 32];
                digest[..4].copy_from_slice(&(!state).to_le_bytes());
                digest
            }
            Self::Sha256(state) => state.finalize().into(),
        }
    }
}
