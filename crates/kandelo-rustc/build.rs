// The SDK stamps every linked program with the program ABI digest. Package
// builds pass the verified SDK value; builds on the build machine calculate
// it from this workspace's snapshot, as kandelo-ffi-adapter does.
#[path = "../../tools/xtask/src/local_abi_identity.rs"]
mod local_abi_identity;

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.parent().unwrap().parent().unwrap().to_path_buf();
    println!("cargo:rerun-if-env-changed=KANDELO_GUEST_PROGRAM_ABI_DIGEST");
    let digest = match std::env::var("KANDELO_GUEST_PROGRAM_ABI_DIGEST") {
        Ok(value) => value,
        Err(_) => {
            println!(
                "cargo:rerun-if-changed={}",
                root.join("abi/snapshot.json").display()
            );
            local_abi_identity::local_abi_contract_digest(
                &root,
                wasm_posix_program_abi::ABI_VERSION,
            )
            .expect("canonical SDK program ABI digest")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
        }
    };
    assert!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "SDK ABI digest must be 64 lowercase hexadecimal digits"
    );
    println!("cargo:rustc-env=KANDELO_GUEST_PROGRAM_ABI_DIGEST={digest}");

    // The build machine's SDK identity covers this program's behaviour by
    // its source, not its bytes: the bytes embed the checkout's paths, and
    // two checkouts of one revision must give Cargo the same identity.
    let mut files = Vec::new();
    collect(&manifest.join("src"), &mut files);
    files.push(manifest.join("build.rs"));
    files.push(manifest.join("Cargo.toml"));
    files.sort();
    let mut hash = Sha256::new();
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        hash.update(file.strip_prefix(&manifest).unwrap().to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(std::fs::read(file).unwrap());
        hash.update([0]);
    }
    println!("cargo:rustc-env=KANDELO_RUSTC_SOURCE_DIGEST={:x}", hash.finalize());
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            files.push(path);
        }
    }
}
