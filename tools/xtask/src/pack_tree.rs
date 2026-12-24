//! `xtask pack-tree <dir> <out.zip>`: pack an installed tree as a lazy
//! archive.
//!
//! A package stages its data files with upstream's own install step and packs
//! the result, so an image installs exactly what upstream installs. The same
//! tree always gives the same bytes: entries are sorted, carry one fixed time,
//! and keep only the executable bit of their mode. Symbolic links stay links.
//!
//! A Wasm program is refused: programs are declared package outputs, which
//! the installer instruments and checks one by one.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;

pub fn run(args: Vec<String>) -> Result<(), String> {
    let [root, out] = args.as_slice() else {
        return Err("usage: xtask pack-tree <dir> <out.zip>".into());
    };
    let count = pack(Path::new(root), Path::new(out))?;
    println!("packed {count} entries into {out}");
    Ok(())
}

fn pack(root: &Path, out: &Path) -> Result<usize, String> {
    let mut paths = Vec::new();
    collect(root, &mut paths)?;
    if paths.is_empty() {
        return Err(format!("{} holds no files", root.display()));
    }
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| format!("{} is not a UTF-8 name", path.display()))?
            .to_owned();
        entries.push((name, path));
    }
    entries.sort();

    let file = fs::File::create(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let mut writer = zip::ZipWriter::new(file);
    let count = entries.len();
    for (name, path) in entries {
        add(&mut writer, &name, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    writer
        .finish()
        .map_err(|e| format!("finish {}: {e}", out.display()))?;
    Ok(count)
}

fn add(writer: &mut zip::ZipWriter<fs::File>, name: &str, path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    // The default time is the format's earliest, 1980-01-01.
    let options = SimpleFileOptions::default().last_modified_time(zip::DateTime::default());
    if metadata.is_symlink() {
        let target = fs::read_link(path).map_err(|e| e.to_string())?;
        let target = target.to_str().ok_or("link target is not UTF-8")?;
        return writer
            .add_symlink(name, target, options)
            .map_err(|e| e.to_string());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if bytes.starts_with(b"\0asm") {
        return Err("a Wasm file must be a declared output or runtime file".into());
    }
    let options = options
        .compression_method(zip::CompressionMethod::Zstd)
        .compression_level(Some(19))
        .unix_permissions(if executable(&metadata) { 0o755 } else { 0o644 });
    writer.start_file(name, options).map_err(|e| e.to_string())?;
    writer.write_all(&bytes).map_err(|e| e.to_string())
}

#[cfg(unix)]
fn executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    false
}

fn collect(dir: &Path, paths: &mut Vec<PathBuf>) -> Result<(), String> {
    let read = |e: std::io::Error| format!("read {}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(read)? {
        let entry = entry.map_err(read)?;
        // Not following links: a link to a directory is one entry.
        if entry.file_type().map_err(read)?.is_dir() {
            collect(&entry.path(), paths)?;
        } else {
            paths.push(entry.path());
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("share/icons")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("share/icons/b.png"), b"b").unwrap();
        symlink("b.png", root.join("share/icons/a.png")).unwrap();
        symlink("icons", root.join("share/pixmaps")).unwrap();
        fs::write(root.join("bin/start"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(root.join("bin/start"), fs::Permissions::from_mode(0o775)).unwrap();
    }

    #[test]
    fn packs_files_links_and_modes_the_same_way_every_time() {
        let temp = tempfile::tempdir().unwrap();
        let (one, two) = (temp.path().join("one"), temp.path().join("two"));
        tree(&one);
        tree(&two);
        let (a, b) = (temp.path().join("a.zip"), temp.path().join("b.zip"));
        assert_eq!(pack(&one, &a).unwrap(), 4);
        pack(&two, &b).unwrap();
        assert_eq!(fs::read(&a).unwrap(), fs::read(&b).unwrap());

        let mut archive = zip::ZipArchive::new(fs::File::open(&a).unwrap()).unwrap();
        let mut seen = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut bytes).unwrap();
            seen.push((
                entry.name().to_owned(),
                entry.unix_mode().unwrap(),
                String::from_utf8(bytes).unwrap(),
            ));
        }
        let expected = [
            ("bin/start", 0o100755, "#!/bin/sh\n"),
            ("share/icons/a.png", 0o120777, "b.png"),
            ("share/icons/b.png", 0o100644, "b"),
            ("share/pixmaps", 0o120777, "icons"),
        ];
        assert_eq!(
            seen,
            expected.map(|(name, mode, bytes)| (name.to_owned(), mode, bytes.to_owned()))
        );
    }

    #[test]
    fn refuses_an_empty_tree_and_a_program() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("bin")).unwrap();
        let out = temp.path().join("out.zip");
        assert!(pack(&root, &out).unwrap_err().contains("holds no files"));
        fs::write(root.join("bin/program"), b"\0asm\x01\0\0\0").unwrap();
        assert!(pack(&root, &out).unwrap_err().contains("declared output"));
    }
}
