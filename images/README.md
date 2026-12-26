# Images

Filesystem image inputs and builders live here.

- `rootfs/` is the source tree for the base root filesystem.
- `vfs/scripts/` builds precomposed VFS images and archive assets used by the
  browser demos and package outputs.
- `ci-base/` builds the Kandelo CI base image; see
  [the CI base image](../docs/ci-base-image.md).

`cargo xtask vfs-image` (`tools/xtask/src/vfs_image_build/`) is the image builder.
Scripts in this directory should compose package outputs into runtime images.

Kandelo-provided images follow the [filesystem layout](../docs/filesystem-layout.md).
Read the [image agent guide](../docs/agent-guidance/images.md) before changing
installed guest paths, archive mounts or runtime-file destinations.
