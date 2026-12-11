//! Provenance of the Khronos GL and EGL headers the SDK sysroot installs.
//!
//! The headers under `libc/musl-overlay/include/{GLES2,GLES3,EGL,KHR}` are
//! committed because the sysroot build is offline. Each one is derived from
//! a pinned Khronos registry revision, recorded with its sha256 in
//! `libc/musl-overlay/include/khronos-sources.json`, in one of three ways:
//!
//! - `copy`: byte-identical to the registry's committed file.
//! - `generated`: the registry's `api/genheaders.py` output for `egl.xml` at
//!   the revision. The registry's own committed EGL headers lag its XML, so
//!   the SDK's were generated from the XML; the generator stamps the
//!   checkout's git revision and the date, which are the only lines the
//!   comparison ignores.
//! - `patched`: the registry's file with a committed patch applied
//!   (`EGL/eglplatform.h`: Kandelo's native display, window and pixmap
//!   handles are pointers, so wasm gets `void *` handles ahead of the
//!   `__unix__` branch, which makes windows and pixmaps integers).
//!
//! `cargo test -p xtask khronos_headers` checks the committed files against
//! the manifest offline. `cargo xtask khronos-headers verify-upstream`
//! fetches the pinned revisions and derives every file again; run it after
//! changing a header or the manifest.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const INCLUDE_DIR: &str = "libc/musl-overlay/include";
pub const MANIFEST: &str = "khronos-sources.json";
/// The include directories whose every header must be listed.
const KHRONOS_DIRS: &[&str] = &["GLES2", "GLES3", "EGL", "KHR"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub sources: BTreeMap<String, Source>,
    pub files: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub repository: String,
    pub revision: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Derivation {
    Copy,
    Generated,
    Patched,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub source: String,
    pub upstream: String,
    pub derivation: Derivation,
    pub spdx: String,
    pub sha256: String,
    #[serde(default)]
    pub patch: Option<String>,
    #[serde(default)]
    pub upstream_sha256: Option<String>,
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    match args.as_slice() {
        [cmd] if cmd == "check" => check(&crate::repo_root().join(INCLUDE_DIR)).map(|n| {
            println!("khronos-headers: {n} headers match the manifest");
        }),
        [cmd] if cmd == "verify-upstream" => verify_upstream(&crate::repo_root().join(INCLUDE_DIR)),
        _ => Err("usage: xtask khronos-headers check|verify-upstream".into()),
    }
}

pub fn load(include: &Path) -> Result<Manifest, String> {
    let path = include.join(MANIFEST);
    let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The file's own `SPDX-License-Identifier`, if it states one.
fn spdx_line(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.split_once("SPDX-License-Identifier:").map(|(_, id)| id.trim()))
}

/// Checks every manifest entry against the committed headers, offline.
/// Returns the number of headers checked.
pub fn check(include: &Path) -> Result<usize, String> {
    let manifest = load(include)?;
    let mut errors = Vec::new();
    for entry in &manifest.files {
        if !manifest.sources.contains_key(&entry.source) {
            errors.push(format!("{}: unknown source {:?}", entry.path, entry.source));
        }
        match (entry.derivation, &entry.patch, &entry.upstream_sha256) {
            (Derivation::Patched, Some(patch), Some(_)) => {
                if !include.join(patch).is_file() {
                    errors.push(format!("{}: patch {patch} is missing", entry.path));
                }
            }
            (Derivation::Patched, _, _) => {
                errors.push(format!("{}: a patched header names its patch and upstream_sha256", entry.path))
            }
            (_, None, None) => {}
            _ => errors.push(format!("{}: only a patched header names a patch", entry.path)),
        }
        let bytes = match fs::read(include.join(&entry.path)) {
            Ok(b) => b,
            Err(e) => {
                errors.push(format!("{}: {e}", entry.path));
                continue;
            }
        };
        let actual = sha256_hex(&bytes);
        if actual != entry.sha256 {
            errors.push(format!("{}: sha256 {actual}, manifest {}", entry.path, entry.sha256));
        }
        if let Some(id) = spdx_line(&String::from_utf8_lossy(&bytes))
            && id != entry.spdx
        {
            errors.push(format!("{}: states SPDX {id}, manifest {}", entry.path, entry.spdx));
        }
    }
    for dir in KHRONOS_DIRS {
        let Ok(read) = fs::read_dir(include.join(dir)) else { continue };
        for file in read.flatten() {
            let name = format!("{dir}/{}", file.file_name().to_string_lossy());
            if name.ends_with(".h") && !manifest.files.iter().any(|e| e.path == name) {
                errors.push(format!("{name}: not in {MANIFEST}"));
            }
        }
    }
    if errors.is_empty() { Ok(manifest.files.len()) } else { Err(errors.join("\n")) }
}

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// Drops the lines `genheaders.py` stamps with the generating checkout's
/// revision and the generation date.
fn without_generation_stamps(text: &str) -> String {
    text.lines()
        .filter(|l| {
            !(l.contains("$Git commit SHA1") || l.contains("$Revision$") || l.contains("$Date$")
                || l.starts_with("/* Generated on date ") || l.starts_with("#define EGL_EGLEXT_VERSION "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Fetches each pinned revision and derives every header again.
fn verify_upstream(include: &Path) -> Result<(), String> {
    check(include)?;
    let manifest = load(include)?;
    let scratch = std::env::var_os("KANDELO_AGENT_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("khronos-headers-{}", std::process::id()));
    let result = (|| {
        let mut errors = Vec::new();
        for (name, source) in &manifest.sources {
            let repo = scratch.join(name);
            fs::create_dir_all(&repo).map_err(|e| format!("create {}: {e}", repo.display()))?;
            git(&repo, &["init", "-q"])?;
            git(&repo, &["fetch", "-q", "--depth", "1", &source.repository, &source.revision])?;
            let tree = scratch.join(format!("{name}-tree"));
            fs::create_dir_all(&tree).map_err(|e| format!("create {}: {e}", tree.display()))?;
            let tar = git(&repo, &["archive", "--format=tar", &source.revision])?;
            let status = Command::new("tar")
                .arg("-x")
                .arg("-C")
                .arg(&tree)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write;
                    child.stdin.take().expect("piped").write_all(&tar)?;
                    child.wait()
                })
                .map_err(|e| format!("tar: {e}"))?;
            if !status.success() {
                return Err(format!("tar failed for {name}"));
            }
            for entry in manifest.files.iter().filter(|e| &e.source == name) {
                let committed = fs::read(include.join(&entry.path)).map_err(|e| format!("{}: {e}", entry.path))?;
                let upstream_path = tree.join(&entry.upstream);
                let derived_ok = match entry.derivation {
                    Derivation::Copy => fs::read(&upstream_path).map_err(|e| format!("{}: {e}", entry.upstream))? == committed,
                    Derivation::Generated => {
                        let api = upstream_path.parent().and_then(Path::parent).expect("api/<dir>/<file>");
                        let target = upstream_path.strip_prefix(api).expect("under api");
                        let out = Command::new("python3")
                            .current_dir(api)
                            .args(["-B", "genheaders.py", "-registry", "egl.xml"])
                            .arg(target)
                            .output()
                            .map_err(|e| format!("genheaders.py: {e}"))?;
                        if !out.status.success() {
                            return Err(format!("genheaders.py {}: {}", entry.upstream, String::from_utf8_lossy(&out.stderr)));
                        }
                        let generated = fs::read_to_string(&upstream_path).map_err(|e| format!("{}: {e}", entry.upstream))?;
                        without_generation_stamps(&generated) == without_generation_stamps(&String::from_utf8_lossy(&committed))
                    }
                    Derivation::Patched => {
                        let original = fs::read(&upstream_path).map_err(|e| format!("{}: {e}", entry.upstream))?;
                        if Some(sha256_hex(&original)) != entry.upstream_sha256 {
                            errors.push(format!("{}: upstream file changed at the pinned revision", entry.path));
                        }
                        let work = scratch.join(format!("{name}-patch"));
                        let target = work.join(&entry.path);
                        fs::create_dir_all(target.parent().expect("dir")).map_err(|e| e.to_string())?;
                        fs::write(&target, &original).map_err(|e| e.to_string())?;
                        let patch = include.join(entry.patch.as_deref().expect("checked"));
                        let status = Command::new("git")
                            .current_dir(&work)
                            .args(["apply", "--unsafe-paths", "-p1"])
                            .arg(&patch)
                            .status()
                            .map_err(|e| format!("git apply: {e}"))?;
                        status.success() && fs::read(&target).map_err(|e| e.to_string())? == committed
                    }
                };
                if derived_ok {
                    println!("khronos-headers: {} matches {} at {}", entry.path, entry.upstream, &source.revision[..10]);
                } else {
                    errors.push(format!("{}: differs from its {:?} derivation of {}", entry.path, entry.derivation, entry.upstream));
                }
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_headers_match_the_manifest() {
        let n = check(&crate::repo_root().join(INCLUDE_DIR)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(n, 9);
    }

    #[test]
    fn a_changed_or_unlisted_header_fails_the_check() {
        let dir = std::env::temp_dir().join(format!("khronos-headers-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("GLES3")).unwrap();
        fs::write(dir.join("GLES3/gl3.h"), "/* SPDX-License-Identifier: MIT */\n").unwrap();
        fs::write(dir.join("GLES3/extra.h"), "").unwrap();
        fs::write(
            dir.join(MANIFEST),
            r#"{"sources":{"opengl":{"repository":"r","revision":"0"}},"files":[
              {"path":"GLES3/gl3.h","source":"opengl","upstream":"api/GLES3/gl3.h","derivation":"copy",
               "spdx":"Apache-2.0","sha256":"00"}]}"#,
        )
        .unwrap();
        let err = check(&dir).unwrap_err();
        let _ = fs::remove_dir_all(&dir);
        assert!(err.contains("GLES3/gl3.h: sha256"), "{err}");
        assert!(err.contains("states SPDX MIT"), "{err}");
        assert!(err.contains("GLES3/extra.h: not in"), "{err}");
    }

    #[test]
    fn generation_stamps_are_the_only_ignored_lines() {
        let a = "a\n** Khronos $Git commit SHA1: 0123 $ on $Git commit date: x $\n/* Generated on date 20260319 */\n#define EGL_EGLEXT_VERSION 20260319\nb";
        let b = "a\n** Khronos $Git commit SHA1: 4567 $ on $Git commit date: y $\n/* Generated on date 20261208 */\n#define EGL_EGLEXT_VERSION 20261208\nb";
        assert_eq!(without_generation_stamps(a), without_generation_stamps(b));
        assert_ne!(without_generation_stamps("a\nb"), without_generation_stamps("a\nc"));
    }
}
