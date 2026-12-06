import { parseManifest } from "../../../../tools/mkrootfs/src/manifest";
import shellPrograms from "../../../../images/vfs/manifests/shell/programs.MANIFEST?raw";

export const COREUTILS_NAMES = parseManifest(shellPrograms).flatMap(entry =>
  entry.kind === "node" && entry.type === "l" && entry.target === "/bin/coreutils" && !entry.path.endsWith("/[")
    ? [entry.path.slice(entry.path.lastIndexOf("/") + 1)]
    : []);
