//! `xtask vfs-image check-layout`: audit finished images against the Kandelo
//! filesystem layout (docs/filesystem-layout.md).
//!
//! The rule is `runtime_core::image_policy::layout_violations`. The image
//! module runs the same function over the tree Node and browser code compose,
//! so a build, a test and a browser page cannot disagree about a layout.

use runtime_core::image_policy::{LayoutInspectError, LayoutScope, layout_violations};
use runtime_core::image_reader::ImageReader;
use runtime_core::block_source::BlockSource;
use std::path::Path;

use super::image_file::ImageFile;

const USAGE: &str = "usage: xtask vfs-image check-layout [--general-purpose] <image>...\n\
Loads each image as the kernel does and checks it against the Kandelo\n\
filesystem layout (docs/filesystem-layout.md): no files under /usr/local,\n\
no world-writable directories in /usr, no command in both /bin and /usr/bin\n\
(or /sbin and /usr/sbin), none of the retired nonstandard roots, a private Dinit\n\
socket directory when Dinit is installed, and home directories when the image has a\n\
/etc/kandelo/demo.json. --general-purpose also requires the system directory skeleton\n\
and essential commands.\n\
Reads names and metadata only; deferred files are never fetched.";

pub fn run(args: &[String]) -> Result<(), String> {
    let (scope, paths) = match args.split_first() {
        Some((option, paths)) if option == "--general-purpose" => (LayoutScope::GeneralPurpose, paths),
        _ => (LayoutScope::Product, args),
    };
    if paths.is_empty() || paths.iter().any(|arg| arg.starts_with('-')) {
        return Err(USAGE.into());
    }
    for path in paths {
        let image = {
            let loaded = super::edit::load_checked(Path::new(path));
            runtime_core::rootfs::reset();
            loaded?
        };
        check_image(&image, path, scope)?;
        println!("FHS layout audit passed: {path}");
    }
    Ok(())
}

/// Audit an image container's bytes.
fn check_image(image: &ImageFile, label: &str, scope: LayoutScope) -> Result<(), String> {
    let fs = ImageReader::open(image)
        .map_err(|error| format!("{label}: read image for layout audit: {error:?}"))?;
    check(&fs, label, scope)
}

/// Audit a mounted image.
pub(crate) fn check<S: BlockSource>(
    fs: &ImageReader<'_, S>,
    label: &str,
    scope: LayoutScope,
) -> Result<(), String> {
    let violations = layout_violations(fs, scope).map_err(|LayoutInspectError { path, errno }| {
        format!("{label}: read {path} for layout audit: {errno:?}")
    })?;
    if violations.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Invalid Kandelo image layout in {label}:\n{}",
        violations.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs_image_build::{build, lock_image_state_for_test, read_manifest};
    use std::fs;
    use wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS;

    fn image(manifest: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        fs::write(repo.join("x"), "x").unwrap();
        let path = repo.join("image.kandelo-manifest");
        fs::write(&path, manifest).unwrap();
        let entries = read_manifest(&[path.to_str().unwrap()]).unwrap();
        let bytes = build(&entries, repo, repo, 8 << 20, KANDELO_REFERENCE_EPOCH_MILLIS, b"").unwrap();
        let out = repo.join("image.kandelo-disk");
        fs::write(&out, bytes).unwrap();
        (workspace, out)
    }

    #[test]
    fn a_conforming_image_passes_and_a_violating_one_names_every_violation() {
        let _image_state = lock_image_state_for_test();
        let (_clean_dir, clean) = image(
            "/bin d 0755\n/bin/sh f 0755 src=x\n/usr d 0755\n/usr/local d 0755\n/usr/local/bin d 0755\n",
        );
        run(&[clean.display().to_string()]).unwrap();
        let strict = run(&["--general-purpose".into(), clean.display().to_string()]).unwrap_err();
        assert!(strict.contains("/boot: expected a directory"));
        assert!(strict.contains("/bin/kill: expected an executable essential command"));
        assert!(!strict.contains("/bin/sh: expected an executable essential command"));

        let (_bad_dir, bad) = image(
            "/bin d 0755\n/bin/sh f 0755 src=x\n/usr d 0755\n/usr/bin d 0755\n\
             /usr/bin/sh f 0755 src=x\n/usr/local d 0755\n/usr/local/tool f 0755 src=x\n",
        );
        let label = bad.display().to_string();
        assert_eq!(
            run(&[label.clone()]),
            Err(format!(
                "Invalid Kandelo image layout in {label}:\n\
                 /usr/local/tool: /usr/local is reserved for the administrator\n\
                 /bin/sh duplicates /usr/bin/sh"
            )),
        );
    }

    #[test]
    fn an_image_that_people_start_has_the_home_directories() {
        let _image_state = lock_image_state_for_test();
        let start = "/etc d 0755\n/etc/kandelo d 0755\n/etc/kandelo/demo.json f 0644 src=x\n/home d 0755\n";
        let (_good_dir, good) =
            image(&format!("{start}/home/maker d 0755 1000 1000\n/root d 0700 0 0\n"));
        run(&[good.display().to_string()]).unwrap();
        let (_bad_dir, bad) = image(&format!("{start}/root d 0755 0 0\n"));
        let label = bad.display().to_string();
        assert_eq!(
            run(&[label.clone()]),
            Err(format!(
                "Invalid Kandelo image layout in {label}:\n\
                 /home/maker: expected a directory with mode 0755 and owner 1000:1000\n\
                 /root: expected a directory with mode 0700 and owner 0:0"
            )),
        );
    }

    #[test]
    fn options_and_an_empty_argument_list_print_usage() {
        assert_eq!(run(&[]), Err(USAGE.into()));
        assert_eq!(run(&["--json".into()]), Err(USAGE.into()));
    }
}
