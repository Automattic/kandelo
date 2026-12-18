//! Compare the live deferred records exposed by runtime-core's image builder API.

use super::{Content, Entry};
use runtime_core::rootfs;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq, Eq)]
struct File {
    inode: u64,
    size: u64,
    archive: u32,
    source: Vec<u8>,
    descriptor: Vec<u8>,
    uri: Vec<u8>,
    digest: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
struct Archive {
    bytes: u64,
    descriptor: Vec<u8>,
    uri: Vec<u8>,
    digest: Vec<u8>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct LazyState {
    files: BTreeMap<Vec<u8>, File>,
    archives: BTreeMap<u32, Archive>,
    retired_archives: BTreeSet<Vec<u8>>,
}

// This is the runtime's live inventory, also used by the image module's
// sm_lazy_entries export. The disk format has its own typed SDEF reader.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        let (bytes, tail) = self
            .0
            .split_at_checked(length)
            .ok_or("truncated deferred inventory")?;
        self.0 = tail;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn blob(&mut self) -> Result<Vec<u8>, String> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }
}

impl LazyState {
    pub(super) fn require_eager() -> Result<(), String> {
        let lazy = Self::capture()?;
        if !lazy.files.is_empty() || !lazy.archives.is_empty() {
            return Err(
                "eager overlays require an image without deferred files or archives".into(),
            );
        }
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.archives.is_empty()
    }

    /// Every deferred file as `(path, inode, size, archive, uri, digest)`, in
    /// path order. `archive` is 0 for a standalone file; a member's address and
    /// digest are its archive's.
    pub(super) fn files(&self) -> impl Iterator<Item = (&[u8], u64, u64, u32, &[u8], &[u8])> {
        self.files.iter().map(|(path, file)| {
            (
                path.as_slice(),
                file.inode,
                file.size,
                file.archive,
                file.uri.as_slice(),
                file.digest.as_slice(),
            )
        })
    }

    /// Every declared archive as `(id, bytes, uri, digest)`.
    pub(super) fn archives(&self) -> impl Iterator<Item = (u32, u64, &[u8], &[u8])> {
        self.archives.iter().map(|(id, archive)| {
            (
                *id,
                archive.bytes,
                archive.uri.as_slice(),
                archive.digest.as_slice(),
            )
        })
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut reader = Reader(bytes);
        let file_count = reader.u32()?;
        let archive_count = reader.u32()?;
        let mut state = Self::default();
        for _ in 0..file_count {
            let path = reader.blob()?;
            let file = File {
                inode: reader.u64()?,
                size: reader.u64()?,
                archive: reader.u32()?,
                source: reader.blob()?,
                descriptor: reader.blob()?,
                uri: reader.blob()?,
                digest: reader.blob()?,
            };
            if state.files.insert(path, file).is_some() {
                return Err("duplicate deferred file in inventory".into());
            }
        }
        for _ in 0..archive_count {
            let id = reader.u32()?;
            let archive = Archive {
                bytes: reader.u64()?,
                descriptor: reader.blob()?,
                uri: reader.blob()?,
                digest: reader.blob()?,
            };
            if state.archives.insert(id, archive).is_some() {
                return Err("duplicate deferred archive in inventory".into());
            }
        }
        if !reader.0.is_empty() {
            return Err("trailing bytes in deferred inventory".into());
        }
        Ok(state)
    }

    pub(super) fn capture() -> Result<Self, String> {
        let error = |error| format!("read deferred inventory: {error:?}");
        let size = rootfs::serialize_lazy_entries(None).map_err(error)?;
        let mut bytes = vec![0; size];
        let written = rootfs::serialize_lazy_entries(Some(&mut bytes)).map_err(error)?;
        if written != size {
            return Err("deferred inventory changed while being read".into());
        }
        Self::decode(&bytes)
    }

    pub(super) fn inherited(stages: &[Vec<Entry>]) -> Result<Self, String> {
        let mut preserved = Self::capture()?;
        let mut materialized = BTreeSet::new();
        for entry in stages.iter().flatten() {
            if let Some(url) = entry.replaced_archive()
                && !preserved.retired_archives.insert(url.as_bytes().to_vec())
            {
                return Err(format!(
                    "{}: duplicate replacement of {url}",
                    entry.location
                ));
            }
            for path in &entry.replaces {
                preserved.files.remove(path.as_bytes());
            }
            if entry.materialize {
                let target =
                    rootfs::resolve_read_symlinks(entry.path.as_bytes()).map_err(|error| {
                        format!("resolve materialized file {}: {error:?}", entry.path)
                    })?;
                let (_, inode, _, _) = rootfs::lazy_info(&target).map_err(|error| {
                    format!("inspect materialized file {}: {error:?}", entry.path)
                })?;
                materialized.insert(inode);
            }
        }
        preserved
            .archives
            .retain(|_, archive| !preserved.retired_archives.contains(&archive.uri));
        preserved.files.retain(|_, file| {
            !materialized.contains(&file.inode)
                && (file.archive == 0 || preserved.archives.contains_key(&file.archive))
        });
        Ok(preserved)
    }

    pub(super) fn check_preserved(&self, actual: &Self) -> Result<(), String> {
        for (path, before) in &self.files {
            if actual.files.get(path) != Some(before) {
                return Err(format!(
                    "shell overlay changed inherited deferred file {}",
                    String::from_utf8_lossy(path)
                ));
            }
        }
        for (id, before) in &self.archives {
            if actual.archives.get(id) != Some(before) {
                return Err(format!(
                    "shell overlay changed inherited deferred archive {id}"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn confirm_archive_replacements(&self, actual: &mut Self) -> Result<(), String> {
        if let Some(archive) = actual.files.values().find_map(|file| {
            actual
                .archives
                .get(&file.archive)
                .filter(|archive| self.retired_archives.contains(&archive.uri))
        }) {
            return Err(format!(
                "overlay left deferred members of replaced archive {}",
                String::from_utf8_lossy(&archive.uri)
            ));
        }
        // The live inventory retains archive metadata after unlink. Disk
        // export omits archives that no deferred inode references.
        actual
            .archives
            .retain(|_, archive| !self.retired_archives.contains(&archive.uri));
        Ok(())
    }

    pub(super) fn check_standalone(
        &self,
        stages: &[Vec<Entry>],
        reused: &BTreeSet<String>,
    ) -> Result<(), String> {
        for entry in stages.iter().flatten() {
            let url = match &entry.content {
                Content::Artifact {
                    lazy_url: Some(url),
                    ..
                }
                | Content::InheritedLazy { url }
                | Content::Lazy { url, .. } => url,
                _ => continue,
            };
            if !self.files.get(entry.path.as_bytes()).is_some_and(|file| {
                // check_stage verified the digest and size of any reused
                // file. Its original transport must survive the overlay.
                file.archive == 0 && (reused.contains(&entry.path) || file.uri == url.as_bytes())
            }) {
                return Err(format!(
                    "{}: {} must remain a standalone deferred file at {url}",
                    entry.location, entry.path
                ));
            }
        }
        Ok(())
    }

    pub(super) fn check_export(mut self, mut actual: Self) -> Result<(), String> {
        // The image writer allocates disk inodes independently of live IDs.
        for file in self.files.values_mut().chain(actual.files.values_mut()) {
            file.inode = 0;
        }
        if self.files.len() != actual.files.len() || self.archives.len() != actual.archives.len() {
            return Err("shell export changed the number of deferred files or archives".into());
        }
        self.check_preserved(&actual)
            .map_err(|error| format!("shell export changed deferred state: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_compares_addresses_and_digests_independently_of_inode_numbers() {
        let file = |inode, digest| File {
            inode,
            size: 7,
            archive: 0,
            source: Vec::new(),
            descriptor: Vec::new(),
            uri: b"kandelo-lazy:fixture.wasm".to_vec(),
            digest: vec![digest; 32],
        };
        let state = |inode, digest| LazyState {
            files: BTreeMap::from([(b"/usr/bin/fixture".to_vec(), file(inode, digest))]),
            ..LazyState::default()
        };
        assert!(state(3, 11).check_preserved(&state(4, 11)).is_err());
        state(3, 11).check_export(state(4, 11)).unwrap();
        assert!(state(3, 11).check_export(state(4, 12)).is_err());
        assert!(LazyState::decode(&[0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }
}
