//! Enforce the existing reviewable eager-content limits before publishing an image.

use runtime_core::rootfs;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use wasm_posix_shared::{Errno, mode};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Budget {
    kind: String,
    version: u32,
    image: String,
    why: String,
    measurement: String,
    raising: String,
    max_eager_bytes: u64,
    max_eager_files: u64,
    max_compressed_bytes: u64,
    measured: Measurement,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Measurement {
    eager_bytes: u64,
    eager_files: u64,
    compressed_bytes: u64,
}

pub(super) struct EagerContent {
    pub(super) bytes: u64,
    pub(super) files: Vec<(String, u64)>,
}

impl Budget {
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        let bytes = crate::local_build::read_stable_file(path, 1, 64 << 10, "image eager budget")?;
        Self::parse(&bytes).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let budget: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid eager budget: {error}"))?;
        if budget.kind != "kandelo-vfs-image-eager-budget" || budget.version != 1 {
            return Err("expected kandelo-vfs-image-eager-budget version 1".into());
        }
        for (field, value) in [
            ("image", &budget.image),
            ("why", &budget.why),
            ("measurement", &budget.measurement),
            ("raising", &budget.raising),
        ] {
            if value.trim().is_empty() {
                return Err(format!("eager budget requires a nonempty {field}"));
            }
        }
        for (field, limit, measured, minimum_slack) in [
            (
                "maxEagerBytes",
                budget.max_eager_bytes,
                budget.measured.eager_bytes,
                0,
            ),
            (
                "maxEagerFiles",
                budget.max_eager_files,
                budget.measured.eager_files,
                4,
            ),
            (
                "maxCompressedBytes",
                budget.max_compressed_bytes,
                budget.measured.compressed_bytes,
                0,
            ),
        ] {
            const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
            if measured == 0 || limit > MAX_SAFE_INTEGER || measured > limit {
                return Err(format!("invalid recorded measurement or limit for {field}"));
            }
            if limit - measured > (measured / 20).max(minimum_slack) {
                return Err(format!("{field} is too far above the recorded measurement"));
            }
        }
        Ok(budget)
    }

    /// The bytes by which a compressed image exceeds the reviewed ceiling.
    pub(super) fn compressed_overage(&self, compressed_bytes: u64) -> Option<u64> {
        compressed_bytes
            .checked_sub(self.max_compressed_bytes)
            .filter(|&over| over > 0)
    }

    pub(super) fn check(
        &self,
        path: &Path,
        content: &EagerContent,
        compressed_bytes: Option<u64>,
    ) -> Result<(), String> {
        let eager_files = content.files.len() as u64;
        let over: Vec<_> = [
            (
                "eager bytes",
                Some(content.bytes),
                self.max_eager_bytes,
                self.measured.eager_bytes,
            ),
            (
                "eager files",
                Some(eager_files),
                self.max_eager_files,
                self.measured.eager_files,
            ),
            (
                "compressed image bytes",
                compressed_bytes,
                self.max_compressed_bytes,
                self.measured.compressed_bytes,
            ),
        ]
        .into_iter()
        .filter_map(|(name, actual, limit, measured)| {
            let actual = actual.filter(|&actual| actual > limit)?;
            Some(format!(
                "  {name}: {actual} exceeds {limit} (recorded {measured})"
            ))
        })
        .collect();
        if !over.is_empty() {
            let mut lines = vec![format!(
                "{} image exceeds its eager-content budget in {}:",
                self.image,
                path.display()
            )];
            lines.extend(over);
            lines.extend(content.contributors());
            return Err(lines.join("\n"));
        }
        if let Some(compressed_bytes) = compressed_bytes {
            println!(
                "{} eager-content budget: {} / {} eager bytes, {} / {} eager files, {} / {} compressed bytes",
                self.image,
                content.bytes,
                self.max_eager_bytes,
                eager_files,
                self.max_eager_files,
                compressed_bytes,
                self.max_compressed_bytes
            );
        }
        Ok(())
    }
}

impl EagerContent {
    pub(super) fn wasm_programs(
        &self,
        mut source: impl FnMut(rootfs::ByteReq, &mut [u8]) -> Result<usize, Errno>,
    ) -> Result<BTreeSet<String>, String> {
        let mut programs = BTreeSet::new();
        let mut magic = [0; 4];
        for (path, size) in &self.files {
            if *size < magic.len() as u64 {
                continue;
            }
            let read = rootfs::read_file_at(path.as_bytes(), 0, &mut magic, &mut source)
                .map_err(|error| format!("read magic of {path}: {error:?}"))?;
            if read != magic.len() {
                return Err(format!("short read of {path}"));
            }
            if &magic == b"\0asm" {
                programs.insert(path.clone());
            }
        }
        Ok(programs)
    }

    pub(super) fn measure() -> Result<Self, String> {
        fn children(dir: &str) -> Result<Vec<String>, Errno> {
            let handle = rootfs::opendir(dir.as_bytes())?;
            let mut name = [0; 4096];
            let mut names = Vec::new();
            let result = loop {
                match rootfs::readdir(handle, &mut name) {
                    Ok(Some((_, _, len))) => match std::str::from_utf8(&name[..len]) {
                        Ok("." | "..") => {}
                        Ok(name) => names.push(name.to_owned()),
                        Err(_) => break Err(Errno::EINVAL),
                    },
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                }
            };
            let closed = rootfs::closedir(handle);
            result.and(closed)?;
            names.sort_unstable();
            Ok(names)
        }
        let mut files = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec!["/".to_owned()];
        while let Some(path) = pending.pop() {
            let mut inspect = || {
                let stat = rootfs::lstat(path.as_bytes())?;
                match stat.st_mode & mode::S_IFMT {
                    mode::S_IFDIR => {
                        let parent = path.trim_end_matches('/');
                        pending.extend(
                            children(&path)?
                                .iter()
                                .rev()
                                .map(|name| format!("{parent}/{name}")),
                        );
                    }
                    mode::S_IFREG
                        if seen.insert(stat.st_ino) && !rootfs::lazy_info(path.as_bytes())?.0 =>
                    {
                        files.push((path.clone(), stat.st_size));
                    }
                    _ => {}
                }
                Ok::<_, Errno>(())
            };
            inspect()
                .map_err(|error| format!("measure eager image content at {path}: {error:?}"))?;
        }
        let bytes = files.iter().map(|(_, size)| size).sum();
        files.sort_unstable_by(|(a, size_a), (b, size_b)| size_b.cmp(size_a).then(a.cmp(b)));
        Ok(Self { bytes, files })
    }

    fn contributors(&self) -> Vec<String> {
        const MAX_CONTRIBUTORS: usize = 12;
        let mut directories = BTreeMap::<&str, (u64, usize)>::new();
        for (path, size) in &self.files {
            let dir = path.rsplit_once('/').expect("absolute file path").0;
            let (bytes, files) = directories
                .entry(if dir.is_empty() { "/" } else { dir })
                .or_default();
            *bytes += size;
            *files += 1;
        }
        let mut directories: Vec<_> = directories.into_iter().collect();
        directories.sort_unstable_by(|(a, (bytes_a, _)), (b, (bytes_b, _))| {
            bytes_b.cmp(bytes_a).then(a.cmp(b))
        });
        let mut lines = vec![
            format!(
                "  current: {} eager bytes in {} files",
                self.bytes,
                self.files.len()
            ),
            "Largest eager directories (bytes, files, directory):".into(),
        ];
        for (dir, (bytes, files)) in directories.into_iter().take(MAX_CONTRIBUTORS) {
            lines.push(format!("  {bytes:>11}  {files:>4}  {dir}"));
        }
        lines.push("Largest eager files (bytes, path):".into());
        for (path, bytes) in self.files.iter().take(MAX_CONTRIBUTORS) {
            lines.push(format!("  {bytes:>11}  {path}"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_resident_inodes_without_reading_deferred_files() {
        let _image_state = super::super::lock_image_state_for_test();
        use super::super::{apply_entries, parse_entry};

        let work = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("fixture"), b"eager bytes").unwrap();
        let entries: Vec<_> = [
            "/bin d 0755",
            "/bin/eager f 0644 src=fixture",
            "/bin/lazy f 0755 lazy_url=kandelo-lazy:fixture lazy_size=1024",
            "/bin/symlink l 0777 target=eager",
        ]
        .iter()
        .map(|line| parse_entry(line, "fixture".into()).unwrap().unwrap())
        .collect();
        rootfs::reset();
        rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        apply_entries(&entries, work.path(), work.path(), None, &mut 0x7fff_0000).unwrap();
        rootfs::link(b"/bin/eager", b"/bin/hardlink").unwrap();
        let content = EagerContent::measure().unwrap();
        rootfs::reset();
        assert_eq!(content.bytes, 11);
        assert_eq!(content.files, [("/bin/eager".into(), 11)]);
    }

    #[test]
    fn uses_the_shell_budget_and_rejects_unreviewed_growth() {
        let path = Path::new("packages/registry/shell/eager-budget.json");
        let bytes = include_bytes!("../../../../packages/registry/shell/eager-budget.json");
        let budget = Budget::parse(bytes).unwrap();
        let content = EagerContent {
            bytes: 5,
            files: vec![("/usr/bin/example".into(), 5)],
        };
        budget
            .check(path, &content, Some(budget.max_compressed_bytes))
            .unwrap();
        let error = budget
            .check(path, &content, Some(budget.max_compressed_bytes + 1))
            .unwrap_err();
        assert!(error.contains("compressed image bytes"));
        assert!(error.contains("/usr/bin/example"));

        let mut json: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        json["maxEagerFiles"] = (budget.measured.eager_files + 20).into();
        assert!(Budget::parse(&serde_json::to_vec(&json).unwrap()).is_err());
        json["maxEagerFiles"] = budget.max_eager_files.into();
        json["why"] = " ".into();
        assert!(Budget::parse(&serde_json::to_vec(&json).unwrap()).is_err());
    }
}
