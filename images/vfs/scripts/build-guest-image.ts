import { readFileSync } from "node:fs";
import { SHELL_DERIVED_IMAGE_WRITER_IO_BUDGET_BYTES } from "../../../web-libs/kandelo-session/src/vfs-capacity";
import { KandeloImageFs } from "../lib/kandelo-image-fs";

/** Load a staged shell-derived snapshot for running a build-time guest. */
export function loadBuildGuestImage(path: string): KandeloImageFs {
  const fs = KandeloImageFs.create();
  fs.setIoBudgetBytes(SHELL_DERIVED_IMAGE_WRITER_IO_BUDGET_BYTES);
  fs.loadImage(new Uint8Array(readFileSync(path)));
  return fs;
}
