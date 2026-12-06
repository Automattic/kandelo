import { readShellManifestFragment } from "./shell-manifest-files.ts";

/** Reuse the shell's multicall paths in images that ship eager coreutils. */
export const COREUTILS_ALIASES = readShellManifestFragment("programs").flatMap(entry =>
  entry.kind === "node" && entry.type === "l" && entry.target === "/bin/coreutils"
    ? [entry.path]
    : []);
