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

    const SHELL_BUDGET: &[u8] =
        include_bytes!("../../../../packages/registry/shell/eager-budget.json");

    #[test]
    fn reports_eager_byte_and_file_overages() {
        let path = Path::new("packages/registry/shell/eager-budget.json");
        let budget = Budget::parse(SHELL_BUDGET).unwrap();
        let compressed = Some(budget.max_compressed_bytes);
        let content = |bytes: u64, files: u64| EagerContent {
            bytes,
            files: (0..files)
                .map(|index| (format!("/usr/bin/tool-{index}"), bytes / files))
                .collect(),
        };
        budget
            .check(
                path,
                &content(budget.max_eager_bytes, budget.max_eager_files),
                compressed,
            )
            .unwrap();

        let error = budget
            .check(path, &content(budget.max_eager_bytes + 1, 2), compressed)
            .unwrap_err();
        assert!(
            error.contains(&format!(
                "  eager bytes: {} exceeds {} (recorded {})",
                budget.max_eager_bytes + 1,
                budget.max_eager_bytes,
                budget.measured.eager_bytes
            )),
            "{error}"
        );
        assert!(
            !error.contains("eager files:") && !error.contains("compressed image bytes:"),
            "{error}"
        );
        assert!(error.contains("/usr/bin/tool-0"), "{error}");

        let error = budget
            .check(path, &content(10, budget.max_eager_files + 1), compressed)
            .unwrap_err();
        assert!(
            error.contains(&format!(
                "  eager files: {} exceeds {} (recorded {})",
                budget.max_eager_files + 1,
                budget.max_eager_files,
                budget.measured.eager_files
            )),
            "{error}"
        );
        assert!(!error.contains("eager bytes:"), "{error}");
    }

    #[test]
    fn excludes_lazy_archive_members_from_the_measurement() {
        use std::io::Write;
        let _image_state = super::super::lock_image_state_for_test();
        let work = tempfile::tempdir().unwrap();
        let dir = work.path();
        std::fs::write(dir.join("fixture"), b"eager bytes").unwrap();
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive
            .start_file(
                "bin/tool",
                zip::write::SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
        archive.write_all(&[7; 4096]).unwrap();
        std::fs::write(
            dir.join("bundle.zip"),
            archive.finish().unwrap().into_inner(),
        )
        .unwrap();
        let manifest = dir.join("image.kandelo-manifest");
        std::fs::write(
            &manifest,
            concat!(
                "/usr d 0755\n",
                "/usr/eager f 0644 src=fixture\n",
                "lazy-archive url=kandelo-lazy:bundle.zip base=/usr\n",
            ),
        )
        .unwrap();
        let disk = super::super::build(
            &super::super::read_manifest(&[manifest.to_str().unwrap()]).unwrap(),
            dir,
            dir,
            4 << 20,
            wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS,
            b"",
        )
        .unwrap();
        rootfs::load_image_for_composition(
            disk.len() as u64,
            super::super::compose::image_source(&disk),
        )
        .unwrap();
        let member = rootfs::lazy_info(b"/usr/bin/tool");
        let content = EagerContent::measure();
        rootfs::reset();
        let (deferred, _, size, archive_id) = member.unwrap();
        assert!(deferred && archive_id != 0);
        assert_eq!(size, 4096);
        let content = content.unwrap();
        assert_eq!(content.bytes, 11);
        assert_eq!(content.files, [("/usr/eager".into(), 11)]);
    }

    #[test]
    fn rejects_malformed_or_unreviewed_budgets() {
        let json: serde_json::Value = serde_json::from_slice(SHELL_BUDGET).unwrap();
        let parse = |edit: fn(&mut serde_json::Value)| {
            let mut json = json.clone();
            edit(&mut json);
            Budget::parse(&serde_json::to_vec(&json).unwrap())
        };
        parse(|_| {}).unwrap();
        // Each limit may sit at most 5% above its measurement.
        parse(|json| {
            let eager = json["measured"]["eagerBytes"].as_u64().unwrap();
            json["maxEagerBytes"] = (eager + eager / 20).into();
        })
        .unwrap();

        let cases: [(&str, fn(&mut serde_json::Value), &str); 14] = [
            (
                "unknown key",
                |json| json["maxEagerDirectories"] = 1.into(),
                "unknown field `maxEagerDirectories`",
            ),
            (
                "unknown measured key",
                |json| json["measured"]["eagerDirectories"] = 1.into(),
                "unknown field `eagerDirectories`",
            ),
            (
                "missing raising",
                |json| {
                    json.as_object_mut().unwrap().remove("raising");
                },
                "missing field `raising`",
            ),
            (
                "blank raising",
                |json| json["raising"] = "\n".into(),
                "requires a nonempty raising",
            ),
            (
                "wrong kind",
                |json| json["kind"] = "kandelo-vfs-image-budget".into(),
                "expected kandelo-vfs-image-eager-budget version 1",
            ),
            (
                "wrong version",
                |json| json["version"] = 2.into(),
                "expected kandelo-vfs-image-eager-budget version 1",
            ),
            (
                "fractional limit",
                |json| json["maxEagerBytes"] = 2486000.5.into(),
                "invalid eager budget",
            ),
            (
                "string limit",
                |json| json["maxCompressedBytes"] = "1325500".into(),
                "invalid eager budget",
            ),
            (
                "negative limit",
                |json| json["maxEagerFiles"] = (-1).into(),
                "invalid eager budget",
            ),
            (
                "zero measurement",
                |json| json["measured"]["eagerFiles"] = 0.into(),
                "invalid recorded measurement or limit for maxEagerFiles",
            ),
            (
                "limit below measurement",
                |json| {
                    json["maxEagerBytes"] =
                        (json["measured"]["eagerBytes"].as_u64().unwrap() - 1).into()
                },
                "invalid recorded measurement or limit for maxEagerBytes",
            ),
            (
                "limit beyond a safe integer",
                |json| {
                    json["maxCompressedBytes"] = (1u64 << 53).into();
                    json["measured"]["compressedBytes"] = (1u64 << 53).into();
                },
                "invalid recorded measurement or limit for maxCompressedBytes",
            ),
            (
                "eager bytes far above measurement",
                |json| {
                    let eager = json["measured"]["eagerBytes"].as_u64().unwrap();
                    json["maxEagerBytes"] = (eager + eager / 20 + 1).into();
                },
                "maxEagerBytes is too far above the recorded measurement",
            ),
            (
                "compressed bytes far above measurement",
                |json| {
                    let compressed = json["measured"]["compressedBytes"].as_u64().unwrap();
                    json["maxCompressedBytes"] = (compressed * 2).into();
                },
                "maxCompressedBytes is too far above the recorded measurement",
            ),
        ];
        for (name, edit, expected) in cases {
            let error = parse(edit).err().unwrap();
            assert!(error.contains(expected), "{name}: {error}");
        }
    }
}
