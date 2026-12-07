import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { readShellManifestFragment } from "../lib/init/shell-manifest-files";
import { installManifestNodes } from "./install-manifest-nodes";

const layout = readShellManifestFragment("runtime-layout");

export function populateShellRuntimeLayout(fs: VfsImageFilesystem): void {
  installManifestNodes(fs, layout);
}
