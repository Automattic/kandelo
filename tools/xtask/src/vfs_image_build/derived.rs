//! Metadata and output limits shared by products assembled from the package shell.

use super::image_file::{digest, no_source};
use runtime_core::{image_policy::Headroom, rootfs};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};
use std::fs::File;
use std::path::Path;
use wasm_posix_shared::ABI_VERSION;

pub(super) const STANDARD_CAPACITY: u64 = 768 << 20;
pub(super) const IO_BUDGET: usize = 48 << 20;
const MIN_FREE_BYTES: u64 = 64 << 20;
const MIN_FREE_INODES: u64 = 8 << 10;
const CREATED_BY: &str = "images/vfs/scripts/savePackageShellDerivedVfsImage";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellMetadata {
    kernel_abi: u32,
    created_by: Option<String>,
    abi_snapshot_sha256: Option<String>,
    base_image: Option<BaseImage>,
    shell_composition: ShellComposition,
    #[serde(default, deserialize_with = "read_package_list")]
    partial_selection: Option<PackageList>,
    #[serde(default, deserialize_with = "read_package_list")]
    optional_packages: Option<PackageList>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ShellComposition {
    schema: u32,
    kind: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BaseImage {
    sha256: String,
    bytes: usize,
    kernel_abi: u32,
}

impl BaseImage {
    /// The image at `path` as it is stored.
    pub(super) fn of(path: &Path) -> Result<Self, String> {
        let digest = File::open(path).and_then(digest);
        let (bytes, sha256) = digest.map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self {
            sha256: sha256.iter().map(|byte| format!("{byte:02x}")).collect(),
            bytes: usize::try_from(bytes).map_err(|_| format!("{} is too large", path.display()))?,
            kernel_abi: ABI_VERSION,
        })
    }

    #[cfg(test)]
    pub(super) fn new(image: &[u8]) -> Self {
        Self {
            sha256: format!("{:x}", Sha256::digest(image)),
            bytes: image.len(),
            kernel_abi: ABI_VERSION,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata<'a> {
    version: u32,
    kernel_abi: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    abi_snapshot_sha256: Option<String>,
    created_by: &'static str,
    capacity: Capacity,
    base_image: &'a BaseImage,
    shell_composition: ShellComposition,
    #[serde(skip_serializing_if = "Option::is_none")]
    partial_selection: Option<PackageList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    optional_packages: Option<PackageList>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capacity {
    max_byte_length: u64,
}

/// The packages a partial shell selected (`partialSelection`) or the
/// optional packages added to the standard shell (`optionalPackages`). An
/// image built on such a shell keeps the record, so it can never pass for one
/// built on the standard shell.
#[derive(Deserialize, Serialize)]
struct PackageList {
    schema: u32,
    packages: Vec<String>,
}

impl PackageList {
    fn is_valid(&self) -> bool {
        self.schema == 1
            && self
                .packages
                .iter()
                .all(|name| super::valid_name(name, false))
    }
}

fn read_package_list<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PackageList>, D::Error> {
    PackageList::deserialize(deserializer).map(Some)
}

pub(super) fn metadata(
    inherited: &[u8],
    base_image: &BaseImage,
    capacity: u64,
) -> Result<Vec<u8>, String> {
    let base: ShellMetadata = serde_json::from_slice(inherited)
        .map_err(|error| format!("invalid package shell metadata: {error}"))?;
    if base.kernel_abi != base_image.kernel_abi
        || base.shell_composition.schema != 1
        || base.shell_composition.kind != "package-rootfs-shell"
    {
        return Err("base image must be the package shell for the current kernel ABI".into());
    }
    if base.partial_selection.as_ref().is_some_and(|list| !list.is_valid()) {
        return Err("invalid partial shell selection".into());
    }
    if base.optional_packages.as_ref().is_some_and(|list| !list.is_valid()) {
        return Err("invalid optional shell package record".into());
    }
    let base_image = if base.created_by.as_deref() == Some(CREATED_BY) {
        let inherited = base
            .base_image
            .as_ref()
            .ok_or("derived image omits its shell binding")?;
        if inherited.kernel_abi != base.kernel_abi
            || inherited.bytes == 0
            || inherited.bytes as u64 > 9_007_199_254_740_991
            || super::digest(&inherited.sha256).is_err()
        {
            return Err("derived image has an invalid shell binding".into());
        }
        inherited
    } else {
        base_image
    };
    serde_json::to_vec(&Metadata {
        version: 1,
        kernel_abi: base.kernel_abi,
        abi_snapshot_sha256: base.abi_snapshot_sha256,
        created_by: CREATED_BY,
        capacity: Capacity {
            max_byte_length: capacity,
        },
        base_image,
        shell_composition: base.shell_composition,
        partial_selection: base.partial_selection,
        optional_packages: base.optional_packages,
    })
    .map_err(|error| error.to_string())
}

pub(super) fn check_headroom() -> Result<(), String> {
    let bounds = Headroom {
        minimum_free_bytes: MIN_FREE_BYTES,
        minimum_free_inodes: MIN_FREE_INODES,
    };
    let outcome = rootfs::check_export_headroom(&bounds, no_source)
        .map_err(|error| format!("inspect derived image headroom: {error:?}"))?;
    if !outcome.met {
        return Err(format!(
            "derived image has {} free bytes and {} free inodes, \
             but requires {MIN_FREE_BYTES} bytes and {MIN_FREE_INODES} inodes",
            outcome.free_bytes, outcome.free_inodes
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_the_encoded_base_and_preserves_partial_selection() {
        let base = BaseImage::new(b"sealed");
        let abi = base.kernel_abi;
        let inherited = format!(
            r#"{{"version":1,"kernelAbi":{abi},"shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}},"partialSelection":{{"schema":1,"packages":["rootfs","bash"]}}}}"#
        );
        let actual = metadata(inherited.as_bytes(), &base, STANDARD_CAPACITY).unwrap();
        let expected = format!(
            r#"{{"version":1,"kernelAbi":{abi},"createdBy":"images/vfs/scripts/savePackageShellDerivedVfsImage","capacity":{{"maxByteLength":{STANDARD_CAPACITY}}},"baseImage":{{"sha256":"{}","bytes":6,"kernelAbi":{abi}}},"shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}},"partialSelection":{{"schema":1,"packages":["rootfs","bash"]}}}}"#,
            base.sha256
        );
        assert_eq!(actual, expected.as_bytes());
        let product = BaseImage::new(b"a product disk derived from that shell");
        assert_eq!(
            metadata(&actual, &product, STANDARD_CAPACITY).unwrap(),
            actual
        );
        assert!(metadata(b"{}", &base, STANDARD_CAPACITY).is_err());
    }

    #[test]
    fn preserves_the_optional_packages_of_an_extended_shell() {
        let base = BaseImage::new(b"extended");
        let abi = base.kernel_abi;
        let record = r#""optionalPackages":{"schema":1,"packages":["zig-browser-bundle"]}"#;
        let inherited = format!(
            r#"{{"version":1,"kernelAbi":{abi},"shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}},{record}}}"#
        );
        let actual = metadata(inherited.as_bytes(), &base, STANDARD_CAPACITY).unwrap();
        let expected = format!(
            r#"{{"version":1,"kernelAbi":{abi},"createdBy":"images/vfs/scripts/savePackageShellDerivedVfsImage","capacity":{{"maxByteLength":{STANDARD_CAPACITY}}},"baseImage":{{"sha256":"{}","bytes":{},"kernelAbi":{abi}}},"shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}},{record}}}"#,
            base.sha256, base.bytes
        );
        assert_eq!(actual, expected.as_bytes());
        let invalid = inherited.replace(r#""schema":1,"packages""#, r#""schema":2,"packages""#);
        assert!(metadata(invalid.as_bytes(), &base, STANDARD_CAPACITY).is_err());
    }

    #[test]
    fn refuses_a_base_that_is_not_the_current_package_shell() {
        let base = BaseImage::new(b"sealed");
        let abi = base.kernel_abi;
        let with = |composition: &str, kernel_abi: u32| {
            let inherited = format!(
                r#"{{"version":1,"kernelAbi":{kernel_abi},"shellComposition":{composition}}}"#
            );
            metadata(inherited.as_bytes(), &base, STANDARD_CAPACITY)
        };
        let shell = r#"{"schema":1,"kind":"package-rootfs-shell"}"#;
        with(shell, abi).unwrap();
        let refused = "base image must be the package shell for the current kernel ABI";
        for composition in [
            r#"{"schema":2,"kind":"package-rootfs-shell"}"#,
            r#"{"schema":0,"kind":"package-rootfs-shell"}"#,
            r#"{"schema":1,"kind":"rootfs"}"#,
        ] {
            assert_eq!(
                with(composition, abi).unwrap_err(),
                refused,
                "{composition}"
            );
        }
        assert_eq!(with(shell, abi + 1).unwrap_err(), refused);
        assert_eq!(with(shell, abi - 1).unwrap_err(), refused);
        // The composition record is closed: an added field is not ignored.
        let error = with(
            r#"{"schema":1,"kind":"package-rootfs-shell","sealed":true}"#,
            abi,
        )
        .unwrap_err();
        assert!(
            error.starts_with("invalid package shell metadata: unknown field `sealed`"),
            "{error}"
        );
        let error = with(r#"{"schema":1}"#, abi).unwrap_err();
        assert!(
            error.starts_with("invalid package shell metadata"),
            "{error}"
        );
        let error = metadata(
            format!(r#"{{"version":1,"kernelAbi":{abi}}}"#).as_bytes(),
            &base,
            STANDARD_CAPACITY,
        )
        .unwrap_err();
        assert!(
            error.contains("missing field `shellComposition`"),
            "{error}"
        );
    }
}
