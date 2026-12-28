// The guest image and command sequence for the in-guest LDC and DUB check,
// shared by the Node runner (guest-dub.ts) and the browser spec
// (apps/browser-demos/test/d-guest-dub.spec.ts).
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { parseZipCentralDirectory } from "../../../images/vfs/lib/zip";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { expandArchiveUnderUsr } from "../../../host/test/fixtures/install-resident-zip";
import { walkAndWrite } from "../../../images/vfs/scripts/vfs-image-helpers";

/** The guest D toolchain: a staged /usr tree, or d-browser-bundle's d.zip
 * served at `url` and mounted at /usr as a lazy archive, as an image mounts
 * it. */
export type GuestDToolchain = { tree: string } | { archive: Uint8Array; url: string };

export const DUB_GUEST_CWD = "/work";
export const DUB_GUEST_ENV = ["PATH=/usr/bin:/bin", "HOME=/root", "TMPDIR=/tmp"];

/** Commands run in order in one booted guest with registry egress. */
export const DUB_GUEST_STEPS: ReadonlyArray<{ argv: string[]; stdout?: RegExp }> = [
  { argv: ["/usr/bin/ldc2", "--version"], stdout: /Default target: wasm32-unknown-kandelo-musl/ },
  { argv: ["/usr/bin/ldc2", "-o-", "quad_precision.d"] },
  { argv: ["/usr/bin/ldc2", "-c", "-g", "debug_info.d"] },
  // Without -of, a program has no extension.
  { argv: ["/usr/bin/ldc2", "-g", "program_name.d"] },
  { argv: ["/work/program_name"] },
  {
    argv: ["/usr/bin/dub", "fetch", "taggedalgebraic@1.0.1", "--verbose"],
    stdout: /1 packages fetched, 0 already present, 0 failed/,
  },
  { argv: ["/usr/bin/dub", "run", "--verbose"], stdout: /DUB guest result 42/ },
  { argv: ["/usr/bin/dub", "test", "--verbose"], stdout: /DUB dependency unittest passed/ },
];

/** Executables the steps above write, each carrying the program ABI. */
export const DUB_GUEST_PROGRAMS = [
  "/work/kandelo-dub-check.wasm",
  "/work/kandelo-dub-check-test-application.wasm",
  "/work/program_name",
];

const bytes = (path: string | URL) => Uint8Array.from(readFileSync(path));

export async function buildDubGuestImage(options: {
  cSdk: Uint8Array;
  d: GuestDToolchain;
}): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(1024 ** 3);
  fs.mkdir("/usr", 0o755);
  fs.mkdir("/usr/bin", 0o755);
  fs.mkdir("/root", 0o755);
  fs.mkdir("/tmp", 0o1777);
  fs.mkdir(DUB_GUEST_CWD, 0o755);
  expandArchiveUnderUsr(fs, options.cSdk, "toolchain archive");
  if ("tree" in options.d) {
    walkAndWrite(fs, options.d.tree, "/usr", { preserveMode: true, preserveSymlinks: true });
  } else {
    const { archive, url } = options.d;
    fs.registerLazyArchive({
      url,
      entries: parseZipCentralDirectory(archive),
      mountPrefix: "/usr",
      integrity: { sha256: createHash("sha256").update(archive).digest("hex"), bytes: archive.byteLength },
    });
  }
  walkAndWrite(fs, fileURLToPath(new URL("dub-project", import.meta.url)), DUB_GUEST_CWD);
  for (const name of ["quad_precision.d", "debug_info.d", "program_name.d"]) {
    fs.writeFile(`${DUB_GUEST_CWD}/${name}`, bytes(new URL(name, import.meta.url)), 0o644);
  }
  return fs.saveImage();
}
