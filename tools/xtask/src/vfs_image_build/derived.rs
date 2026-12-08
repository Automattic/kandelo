//! Metadata and output limits shared by products assembled from the package shell.

use runtime_core::{
    image_policy::{self, Headroom, PolicyViolation},
    kandelo_image_fs::{KandeloImageFs, unwrap_vfsi},
    rootfs::{self, ByteReq},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wasm_posix_shared::{ABI_VERSION, Errno};

pub(super) const STANDARD_CAPACITY: u64 = 768 << 20;
pub(super) const IO_BUDGET: usize = 48 << 20;
const MIN_FREE_BYTES: u64 = 64 << 20;
const MIN_FREE_INODES: u64 = 8 << 10;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellMetadata {
    kernel_abi: u32,
    abi_snapshot_sha256: Option<String>,
    shell_composition: ShellComposition,
    #[serde(default, deserialize_with = "read_selection")]
    partial_selection: Option<PartialSelection>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ShellComposition {
    schema: u32,
    kind: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BaseImage {
    sha256: String,
    bytes: usize,
    kernel_abi: u32,
}

impl BaseImage {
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
    partial_selection: Option<PartialSelection>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capacity {
    max_byte_length: u64,
}

#[derive(Deserialize, Serialize)]
struct PartialSelection {
    schema: u32,
    packages: Vec<String>,
}

fn read_selection<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PartialSelection>, D::Error> {
    PartialSelection::deserialize(deserializer).map(Some)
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
    if base.partial_selection.as_ref().is_some_and(|selection| {
        selection.schema != 1
            || !selection
                .packages
                .iter()
                .all(|name| super::valid_name(name, false))
    }) {
        return Err("invalid partial shell selection".into());
    }
    serde_json::to_vec(&Metadata {
        version: 1,
        kernel_abi: base.kernel_abi,
        abi_snapshot_sha256: base.abi_snapshot_sha256,
        created_by: "images/vfs/scripts/savePackageShellDerivedVfsImage",
        capacity: Capacity {
            max_byte_length: capacity,
        },
        base_image,
        shell_composition: base.shell_composition,
        partial_selection: base.partial_selection,
    })
    .map_err(|error| error.to_string())
}

pub(super) fn check_headroom(
    source: &mut dyn FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), String> {
    let bounds = Headroom {
        minimum_free_bytes: MIN_FREE_BYTES,
        minimum_free_inodes: MIN_FREE_INODES,
    };
    let outcome = rootfs::check_export_headroom(&bounds, source)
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

pub(super) fn check_image(image: &[u8], capacity: u64) -> Result<(), String> {
    let body = unwrap_vfsi(image).map_err(|error| format!("inspect derived image: {error:?}"))?;
    let fs = KandeloImageFs::mount(body)
        .map_err(|error| format!("mount derived image for capacity check: {error:?}"))?;
    if image.len() as u64 > capacity {
        return Err(format!(
            "derived image does not fit its {capacity}-byte profile"
        ));
    }
    image_policy::check_capacity(&fs, capacity)
        .map_err(|error| format!("validate derived image capacity: {error:?}"))?;
    image_policy::check_wasm_artifacts(&fs, ABI_VERSION, &[]).map_err(|violation| match violation {
        PolicyViolation::StaleWasmArtifacts { failures } => {
            format!(
                "derived image has invalid Wasm artifacts:\n{}",
                failures.join("\n")
            )
        }
        error => format!("validate derived image Wasm artifacts: {error:?}"),
    })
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
        assert!(metadata(b"{}", &base, STANDARD_CAPACITY).is_err());
    }
}
