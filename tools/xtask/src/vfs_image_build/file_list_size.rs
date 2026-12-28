//! What the file list of an image costs to download.
//!
//! WHY: nearly all files of the shell image are only names, whose content is
//! fetched when a program opens them. So what the image format writes for each
//! name decides the size of the download. KIFS v3 (#2243) made the shell image
//! 163 KB larger, and nobody saw it, because the check of the real image
//! (`eager_budget`) needs every package of the shell. This one needs none, so
//! each pull request that changes how an image is written runs it. It cannot
//! see packages that grow.

use std::collections::HashSet;

use runtime_core::rootfs;
use wasm_posix_shared::Errno;

use super::{begin, export_image, image_file::compress_image};

/// Compressed size of the image below when the limit was last set: with KIFS
/// v3 and its index pages together (#2601).
///
/// To change it: first ask whether the new bytes can be saved, since every
/// visitor downloads them before the first prompt. If they are needed, record
/// the size that the failure names here, and say in the commit what each file
/// costs more and why. The limit of the real image
/// (`packages/registry/shell/eager-budget.json`) grows by about as much. When
/// the format gets smaller, lower the number in the same change.
const MEASURED: usize = 955_991;
/// 3 % above, so that small changes do not alarm. The change to KIFS v3 was
/// 18 %.
const LIMIT: usize = MEASURED + MEASURED / 100 * 3;

/// The shape of the shell image of 28 December 2026.
const DIRECTORIES: usize = 2_804;
const LINKS: usize = 414;
const FILES_WITH_BYTES: usize = 139;
/// Fetched one by one, each with an address and a digest.
const DEFERRED_FILES: usize = 251;
/// The files in each of the 20 largest archives that are fetched whole.
const LARGE_ARCHIVES: [usize; 20] = [
    101, 119, 167, 189, 250, 251, 293, 452, 491, 590, 707, 745, 1_620, 1_850, 1_908, 2_134, 2_319, 2_797,
    3_612, 4_276,
];
/// The other 209 archives, with 914 files: how many files, and how many archives
/// hold that many.
const SMALL_ARCHIVES: [(usize, usize); 23] = [
    (1, 155), (2, 14), (3, 8), (4, 10), (5, 2), (7, 1), (9, 1), (10, 1), (12, 1), (13, 2), (15, 1), (25, 1),
    (26, 2), (29, 1), (30, 1), (32, 1), (33, 1), (42, 1), (52, 1), (55, 1), (61, 1), (74, 1), (93, 1),
];

/// Made-up numbers and names, the same in each run.
struct Made(u64);

impl Made {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        ((self.0 >> 33) % limit as u64) as usize
    }

    fn word(&mut self) -> String {
        const PARTS: [&str; 48] = [
            "ab", "act", "al", "an", "ar", "ba", "be", "ca", "co", "com", "con", "de", "di", "do", "ed", "en",
            "er", "ex", "fi", "for", "ge", "in", "is", "la", "le", "li", "lo", "ma", "me", "mi", "mo", "na",
            "ne", "no", "on", "or", "pa", "per", "pro", "ra", "re", "ri", "se", "st", "ta", "te", "ti", "un",
        ];
        (0..2 + self.below(2)).map(|_| PARTS[self.below(PARTS.len())]).collect()
    }

    fn name(&mut self) -> String {
        match self.below(3) {
            0 => self.word(),
            1 => format!("{}-{}", self.word(), self.word()),
            _ => format!("{}_{}", self.word(), self.word()),
        }
    }

    /// Half of all files have less than 1,400 bytes, few have many.
    fn size(&mut self) -> u64 {
        let bits = 6 + self.below(5) + self.below(5);
        (1 << bits) + self.below(1 << bits) as u64
    }

    fn digest(&mut self) -> [u8; 32] {
        core::array::from_fn(|_| self.below(256) as u8)
    }
}

struct Archive {
    id: u32,
    address: String,
    digest: [u8; 32],
}

fn done(path: &str, result: Result<(), Errno>) {
    result.unwrap_or_else(|error| panic!("{path}: {error:?}"));
}

fn directory(path: &str) {
    done(path, rootfs::mkdir(path.as_bytes(), 0o755, 0, 0));
}

fn member(path: &str, size: u64, archive: &Archive) {
    let source = path.trim_start_matches("/usr/").as_bytes();
    done(path, rootfs::insert_lazy_file(path.as_bytes(), archive.id, source, size, 0o644, 0, 0, 0, b"", b"", b""));
}

/// Folders below `root`, mostly small and up to a few levels deep.
fn folders(made: &mut Made, root: &str, count: usize) -> Vec<String> {
    let mut all = vec![root.to_owned()];
    directory(root);
    while all.len() < count {
        let parent = all[made.below(all.len())].clone();
        let path = format!("{parent}/{}{}", made.word(), all.len());
        directory(&path);
        all.push(path);
    }
    all
}

/// Make them, and return how many.
fn make_files() -> usize {
    let made = &mut Made(1);
    let mut paths = HashSet::new();
    for path in ["/usr", "/usr/bin", "/usr/share"] {
        directory(path);
    }
    let members: usize = LARGE_ARCHIVES.iter().sum();
    let small: usize = SMALL_ARCHIVES.iter().map(|(files, archives)| files * archives).sum();
    let mut folders_left = DIRECTORIES - 3;
    let mut id = 0;
    let mut archive = |made: &mut Made, name: &str, bytes: u64| {
        id += 1;
        let archive = Archive { id, address: format!("binaries/programs/wasm32/{name}.zip"), digest: made.digest() };
        done(name, rootfs::declare_archive(id, bytes));
        done(name, rootfs::set_archive_source(id, archive.address.as_bytes(), &archive.digest));
        archive
    };
    for (index, count) in LARGE_ARCHIVES.into_iter().enumerate() {
        let name = format!("{}{index}", made.word());
        let source = archive(made, &name, 4_000 * count as u64);
        let last = index + 1 == LARGE_ARCHIVES.len();
        let mine = if last { folders_left } else { count * DIRECTORIES / members };
        folders_left -= mine;
        let all = folders(made, &format!("/usr/share/{name}"), mine);
        // As in the packages, the files of a folder share their extension.
        let endings = [".rst", ".png", ".go", ".h", ".vim", ".cmake", ".rb", ".js", ".pm", ".py", ""];
        for number in 0..count {
            let folder = made.below(all.len()) * made.below(all.len()) / all.len();
            let (folder, ending) = (&all[folder], endings[(index + folder / 8) % endings.len()]);
            let mut path = format!("{folder}/{}{ending}", made.name());
            if !paths.insert(path.clone()) {
                path = format!("{folder}/{}{number}{ending}", made.name());
            }
            member(&path, made.size(), &source);
        }
    }
    for (files, archives) in SMALL_ARCHIVES {
        for number in 0..archives {
            let name = format!("{}{files}-{number}", made.word());
            let source = archive(made, &name, 9_000 * files as u64);
            for file in 0..files {
                member(&format!("/usr/share/{}{files}-{number}-{file}.1", made.word()), made.size(), &source);
            }
        }
    }
    for number in 0..DEFERRED_FILES {
        let path = format!("/usr/bin/{}{number}", made.word());
        let (size, address, digest) = (40 * made.size(), format!("binaries/programs/wasm32{path}.wasm"), made.digest());
        let file = path.as_bytes();
        done(&path, rootfs::insert_lazy_file(file, 0, b"", size, 0o755, 0, 0, 0, address.as_bytes(), &digest, b""));
    }
    for number in 0..FILES_WITH_BYTES {
        let path = format!("/usr/share/{}{number}.conf", made.word());
        let text: String = (0..40).map(|_| made.name() + "\n").collect();
        let written = rootfs::write_file_at(path.as_bytes(), 0, text.as_bytes(), 0o644, true, |_, _| Err(Errno::EIO));
        assert_eq!(written, Ok(text.len()), "{path}");
    }
    for number in 0..LINKS {
        let path = format!("/usr/bin/{}-{number}", made.word());
        done(&path, rootfs::symlink(format!("../share/{}", made.name()).as_bytes(), path.as_bytes(), 0, 0));
    }
    DIRECTORIES + LINKS + FILES_WITH_BYTES + DEFERRED_FILES + members + small
}

#[test]
fn the_file_list_of_an_image_stays_small() {
    let _image_state = super::lock_image_state_for_test();
    let directory = tempfile::tempdir().unwrap();
    let output = &directory.path().join("image");
    begin(output).unwrap();
    let names = make_files();
    assert_eq!(names, 29_393, "as many as the shell image has");
    let image = export_image(512 << 20, 1_700_000_000_000, b"", output).unwrap().bytes();
    rootfs::reset();
    let mut compressed = Vec::new();
    compress_image(&image[..], image.len() as u64, &mut compressed).unwrap();
    assert!(
        compressed.len() <= LIMIT,
        "an image with {names} names takes {} compressed bytes, over the limit of {LIMIT}. {MEASURED} were measured last; \
         see `MEASURED` in {}",
        compressed.len(),
        file!(),
    );
}
