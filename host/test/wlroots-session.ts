import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolveBinary } from "../src/shared/binary-resolver";
import { sharedMemoryProgramPath } from "../src/program/shared-memory-program";
import { ensureDirRecursive, writeVfsBinary } from "../../images/vfs/lib/image-helpers";
import type { VfsImageFilesystem } from "../../images/vfs/lib/vfs-image-filesystem";
import { extractZipEntry, parseZipCentralDirectory } from "../../images/vfs/lib/zip";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { groupedFixture } from "./centralized-test-helper";
import { DISPLAY_GROUP } from "./support/memory-group";
import type { MemoryGroupLaunch } from "../src/shared/memory-group-launch";

type Compositor = "cage" | "sway" | "labwc";

/** The card has a render node, so wlroots' automatic choice is its GLES2
 *  renderer, which draws through the kgpu driver (kgpu-desktop.test.ts
 *  covers it). These smokes ask for the pixman renderer, which composites
 *  into dumb buffers. */
export const WLROOTS_ENV = [
  "LIBSEAT_BACKEND=noop",
  "WLR_RENDERER=pixman",
  "XDG_RUNTIME_DIR=/tmp",
];

interface SessionFile {
  path: string;
  bytes: Uint8Array;
  mode: number;
}

function sessionArtifacts(compositor: Compositor) {
  return {
    program: resolveBinary(`programs/${compositor}/${compositor}.wasm`),
    xkb: resolveBinary(`programs/${compositor}/xkeyboard-config.zip`),
    quirks: resolveBinary(`programs/${compositor}/libinput-quirks.zip`),
  };
}

export function requireSession(compositor: Compositor): void {
  sessionArtifacts(compositor);
}

export function compositorBytes(compositor: Compositor): ArrayBuffer {
  const buf = readFileSync(sessionArtifacts(compositor).program!);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

function unpackZip(fs: VfsImageFilesystem, root: string, zipPath: string): void {
  const zip = new Uint8Array(readFileSync(zipPath));
  for (const entry of parseZipCentralDirectory(zip)) {
    if (entry.isDirectory) continue;
    const target = `${root}/${entry.fileName}`;
    ensureDirRecursive(fs, target.slice(0, target.lastIndexOf("/")));
    writeVfsBinary(fs, target, extractZipEntry(zip, entry), 0o644);
  }
}

/** A machine root for a wlroots session: /tmp for the Wayland socket, the
 *  keymap rules and libinput quirks the compositor's libraries read, and
 *  `files`. */
export function sessionRootfs(
  compositor: Compositor,
  files: SessionFile[],
): Promise<Uint8Array> {
  const { xkb, quirks } = sessionArtifacts(compositor);
  const fs = KandeloImageFs.create();
  fs.mkdir("/tmp", 0o1777);
  for (const file of files) {
    ensureDirRecursive(fs, file.path.slice(0, file.path.lastIndexOf("/")));
    writeVfsBinary(fs, file.path, file.bytes, file.mode);
  }
  unpackZip(fs, "/usr/share/X11/xkb", xkb!);
  unpackZip(fs, "/usr/share/libinput", quirks!);
  return fs.saveImage();
}

/** The display group a session's roots start in: the first creates it and
 *  the others join it, as launches through `kandelo-memgroup` do. */
export const SESSION_MEMORY_GROUP: MemoryGroupLaunch = DISPLAY_GROUP;

const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

/** `ordinary` at `path`, and its grouped image where exec and
 *  `spawn(..., { memoryGroup: SESSION_MEMORY_GROUP })` find it.
 *
 *  WHY grouped: every machine is a kgpu display machine, which gives dumb
 *  buffers only to memory-group processes (`refuse_ordinary_dumb`). The
 *  pixman renderer composites into dumb buffers, and libgbm and libkwl
 *  clients allocate them too. `grouped` is the package's own grouped
 *  output where it has one; a test fixture is converted here. */
export function groupedProgram(path: string, ordinary: Uint8Array, grouped = groupedFixture(ordinary)): SessionFile[] {
  return [
    { path, bytes: ordinary, mode: 0o755 },
    { path: sharedMemoryProgramPath(sha256(ordinary)), bytes: grouped, mode: 0o755 },
  ];
}

/** The compositor at /usr/bin/<compositor>, grouped from its package's
 *  `-shared.zip` output. Launch it with `spawn` and
 *  `memoryGroup: SESSION_MEMORY_GROUP`. */
export function compositorFiles(compositor: "cage" | "sway"): SessionFile[] {
  return packageProgram(`/usr/bin/${compositor}`, `programs/${compositor}/${compositor}`);
}

/** A package program (`<output>.wasm`) at `path`, grouped from its
 *  `<output>-shared.zip`. */
export function packageProgram(path: string, output: string): SessionFile[] {
  const archive = new Uint8Array(readFileSync(resolveBinary(`${output}-shared.zip`)!));
  const entries = parseZipCentralDirectory(archive);
  if (entries.length !== 1 || entries[0]!.fileName !== "program.wasm") {
    throw new Error(`${output}-shared.zip must hold exactly program.wasm`);
  }
  return groupedProgram(path, new Uint8Array(readFileSync(resolveBinary(`${output}.wasm`)!)),
    extractZipEntry(archive, entries[0]!));
}
