//! `xtask deqp-glsl-corpus <out-dir>`: stage dEQP's GLES 2 and GLES 3
//! shader corpora for `crates/kandelo-glsl/tests/deqp_corpus.rs`.
//!
//! The corpora are `data/gles2/shaders/*.test` and
//! `data/gles3/shaders/*.test` from the VK-GL-CTS archive
//! `packages/registry/graphics-cts/package.toml` pins, acquired through the
//! verified source-archive cache local builds use (sha256-checked, shared
//! across worktrees), so it is the exact revision the graphics-cts package
//! builds dEQP from. Only those files are extracted; the corpus is derived
//! at test time and never committed (slice 4a plan decision E3).
//!
//! `<out-dir>` receives the `.test` files in `gles2/` and `gles3/`, and a
//! `SOURCE` stamp naming the
//! archive URL and sha256; the test compares the stamp with the manifest,
//! so a manifest bump makes a stale corpus fail loudly. An existing
//! `<out-dir>` is replaced only if it holds a stamp (it was made here).

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::pkg_manifest::DepsManifest;

const PACKAGE_MANIFEST: &str = "packages/registry/graphics-cts/package.toml";
const STAMP: &str = "SOURCE";

pub fn run(args: Vec<String>) -> Result<(), String> {
    let [out] = args.as_slice() else {
        return Err("usage: xtask deqp-glsl-corpus <out-dir>".into());
    };
    let root = crate::repo_root();
    let out = {
        let p = PathBuf::from(out);
        if p.is_relative() { root.join(p) } else { p }
    };
    let manifest = DepsManifest::load(&root.join(PACKAGE_MANIFEST))?;
    let (url, sha256) = (&manifest.source.url, &manifest.source.sha256);
    let cache_root = crate::local_build::default_source_cache_root()?;
    let archive = crate::source_archive_cache::fetch_verified_archive(&cache_root, url, sha256)?;

    let parent = out
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", out.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let staging = parent.join(format!(
        ".{}.staging-{}",
        out.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|e| format!("remove {}: {e}", staging.display()))?;
    }
    fs::create_dir(&staging).map_err(|e| format!("create {}: {e}", staging.display()))?;
    let result = extract_corpus(&archive, &staging).and_then(|count| {
        fs::write(
            staging.join(STAMP),
            format!("url = {url}\nsha256 = {sha256}\n"),
        )
        .map_err(|e| format!("write stamp: {e}"))?;
        replace_output(&staging, &out)?;
        Ok(count)
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    let count = result?;
    println!("{}: {count} .test files from {url}", out.display());
    Ok(())
}

/// The corpora, by the directory name the archive and the output share.
const CORPORA: [&str; 2] = ["gles2", "gles3"];

/// Where a corpus member lands under the output directory:
/// `<top>/data/<corpus>/shaders/<name>.test` with a plain name becomes
/// `<corpus>/<name>.test`; every other archive path is `None`.
fn corpus_member_name(path: &Path) -> Option<String> {
    let parts: Vec<_> = path.components().collect();
    let [
        Component::Normal(_top),
        Component::Normal(d),
        Component::Normal(g),
        Component::Normal(s),
        Component::Normal(file),
    ] = parts.as_slice()
    else {
        return None;
    };
    let corpus = CORPORA.into_iter().find(|c| *g == std::ffi::OsStr::new(c))?;
    if (*d, *s) != ("data".as_ref(), "shaders".as_ref()) {
        return None;
    }
    let file = file.to_str()?;
    let stem = file.strip_suffix(".test")?;
    (!stem.is_empty() && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then(|| format!("{corpus}/{file}"))
}

fn extract_corpus(archive: &Path, dest: &Path) -> Result<usize, String> {
    let file = fs::File::open(archive).map_err(|e| format!("open {}: {e}", archive.display()))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for corpus in CORPORA {
        fs::create_dir(dest.join(corpus)).map_err(|e| format!("create {corpus}: {e}"))?;
    }
    let mut counts = [0usize; CORPORA.len()];
    for entry in tar
        .entries()
        .map_err(|e| format!("read {}: {e}", archive.display()))?
    {
        let mut entry = entry.map_err(|e| format!("read {}: {e}", archive.display()))?;
        let path = entry
            .path()
            .map_err(|e| format!("archive path: {e}"))?
            .into_owned();
        let Some(name) = corpus_member_name(&path) else {
            continue;
        };
        if !entry.header().entry_type().is_file() {
            return Err(format!(
                "{} is not a regular file in the archive",
                path.display()
            ));
        }
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        fs::write(dest.join(&name), bytes).map_err(|e| format!("write {name}: {e}"))?;
        let corpus = CORPORA.iter().position(|c| name.starts_with(c)).unwrap_or(0);
        counts[corpus] += 1;
    }
    for (corpus, count) in CORPORA.iter().zip(counts) {
        if count == 0 {
            return Err(format!(
                "{} holds no data/{corpus}/shaders/*.test files",
                archive.display()
            ));
        }
    }
    Ok(counts.iter().sum())
}

fn replace_output(staging: &Path, out: &Path) -> Result<(), String> {
    match fs::symlink_metadata(out) {
        Ok(meta) => {
            if !meta.is_dir() || !out.join(STAMP).is_file() {
                return Err(format!(
                    "{} exists and was not made by deqp-glsl-corpus (no {STAMP} stamp); \
                     choose another directory",
                    out.display()
                ));
            }
            fs::remove_dir_all(out).map_err(|e| format!("remove {}: {e}", out.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("inspect {}: {e}", out.display())),
    }
    fs::rename(staging, out).map_err(|e| format!("rename to {}: {e}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_gles2_and_gles3_shader_tests() {
        let name = |p: &str| corpus_member_name(Path::new(p));
        assert_eq!(
            name("VK-GL-CTS-x/data/gles2/shaders/preprocessor.test").as_deref(),
            Some("gles2/preprocessor.test")
        );
        assert_eq!(
            name("VK-GL-CTS-x/data/gles3/shaders/switch.test").as_deref(),
            Some("gles3/switch.test")
        );
        for other in [
            "VK-GL-CTS-x/data/gles2/shaders/",
            "VK-GL-CTS-x/data/gles31/shaders/preprocessor.test",
            "VK-GL-CTS-x/data/gles3/shaders/../a.test",
            "VK-GL-CTS-x/data/gles2/shaders/sub/a.test",
            "VK-GL-CTS-x/data/gles2/shaders/a.txt",
            "VK-GL-CTS-x/data/gles2/shaders/.test",
            "VK-GL-CTS-x/data/gles2/shaders/../a.test",
            "data/gles2/shaders/a.test",
        ] {
            assert_eq!(name(other), None, "{other}");
        }
    }
}
