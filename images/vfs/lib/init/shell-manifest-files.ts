import { fileURLToPath } from "node:url";
import { loadManifestFiles } from "../../../../tools/mkrootfs/src/manifest-files.ts";

const fragments = [
  "eager-files", "eager-archives", "programs", "llvm-programs", "dev-programs",
  "wasm-tools", "archives", "dev-archives", "archive-links", "data",
  "game-data", "game-state", "exchange-rules", "scummvm-launchers", "scummvm-data", "nethack-state",
  "runtime-layout", "profiles", "page-terminal", "sdl2-presets", "init", "sessions", "session-clients",
] as const;

export function readShellManifestFragment(name: typeof fragments[number] | "layered-base" | "layered-eager" | "layered-magic") {
  return loadManifestFiles([
    fileURLToPath(new URL(`../../manifests/shell/${name}.MANIFEST`, import.meta.url)),
  ]);
}

export function readShellContents() {
  return fragments.flatMap(readShellManifestFragment);
}
