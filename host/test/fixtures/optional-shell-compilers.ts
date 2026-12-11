// The optional guest compilers (packages/registry/shell/optional-packages.json)
// as each language's existing check runs them, written as shell scripts so
// one booted shell can run them all. A partial shell (host/test/
// partial-image.test.ts) and a full shell built with
// `./run.sh local-build --with-package-group compilers-extra`
// (host/test/extended-shell-image.test.ts and the browser specs' full-image
// mode) run the same scripts.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { normalizeImageOwnedLazyReference } from "../../src/vfs/vfs-asset-group-reference";
import { DUB_GUEST_PROGRAMS, DUB_GUEST_STEPS } from "../../../sdk/d/test/guest-dub-image";
import { swiftCompileArgv, swiftLinkArgv } from "./swift-compiler";

/** The standard shell image the local build publishes. */
export const SHELL_IMAGE = "local-binaries/source-only-v1/programs/wasm32/shell.kandelo-disk";

/** The optional packages an image records in its metadata, sorted. */
export function imageOptionalPackages(image: Uint8Array): string[] {
  const metadata = KandeloImageFs.readImageMetadata(image) as Record<string, unknown> | null;
  const record = metadata?.optionalPackages as { schema?: unknown; packages?: unknown } | undefined;
  if (record === undefined) return [];
  if (record.schema !== 1 || !Array.isArray(record.packages) ||
    record.packages.some((name) => typeof name !== "string")) {
    throw new Error("image records an invalid optionalPackages entry");
  }
  return record.packages as string[];
}

/** The published shell image, when it was built with optional packages. */
export function extendedShellImage(repoRoot: string): { path: string; optional: string[] } | null {
  const path = join(repoRoot, SHELL_IMAGE);
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(readFileSync(path));
  } catch {
    return null;
  }
  const optional = imageOptionalPackages(bytes);
  return optional.length === 0 ? null : { path, optional };
}

/** The published package member a `kandelo-lazy:` reference names. */
export function lazyMemberPath(repoRoot: string, uri: string): string {
  const relativePath = normalizeImageOwnedLazyReference(uri).replace(/^assets\//, "");
  return join(repoRoot, "local-binaries/source-only-v1", relativePath);
}

/** Every `kandelo-lazy:` reference an image makes, each with its published member. */
export function imageLazyMembers(repoRoot: string, image: Uint8Array): Map<string, string> {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  const lazy = fs.lazyEntries();
  const uris = new Set([
    ...lazy.files.filter((file) => file.archiveId === 0).map((file) => file.uri),
    ...lazy.archives.map((archive) => archive.uri),
  ]);
  return new Map([...uris].filter((uri) => uri.startsWith("kandelo-lazy:"))
    .map((uri) => [uri, lazyMemberPath(repoRoot, uri)]));
}

/** `image` with `files` added (directories created as needed), as new bytes. */
export async function withGuestFiles(
  image: Uint8Array,
  files: ReadonlyArray<{ path: string; bytes: Uint8Array; mode?: number; uid?: number; gid?: number }>,
): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  for (const file of files) {
    const parts = file.path.split("/").slice(1, -1);
    for (let index = 1; index <= parts.length; index += 1) {
      const dir = `/${parts.slice(0, index).join("/")}`;
      try { fs.lstat(dir); } catch {
        fs.mkdir(dir, 0o755);
        if (file.uid !== undefined) fs.chown(dir, file.uid, file.gid ?? file.uid);
      }
    }
    fs.writeFile(file.path, file.bytes, file.mode ?? 0o644);
    if (file.uid !== undefined) fs.chown(file.path, file.uid, file.gid ?? file.uid);
  }
  return fs.saveImage();
}

function quote(value: string): string {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

function heredoc(path: string, text: string, marker: string): string[] {
  return [`cat > ${path} <<'${marker}'`, text.trimEnd(), marker];
}

/** The Fortran check (packages/registry/flang/fixtures): C and Fortran linked together. */
export function fortranSmokeProbe(repoRoot: string): string {
  const fixtures = join(repoRoot, "packages/registry/flang/fixtures");
  return [
    "flang --version",
    ...heredoc("interop.c", readFileSync(join(fixtures, "interop.c"), "utf8"), "KANDELO_C_SOURCE"),
    ...heredoc("smoke.f90", readFileSync(join(fixtures, "smoke.f90"), "utf8"), "KANDELO_FORTRAN_SOURCE"),
    "cc -c interop.c -o interop.o",
    "flang smoke.f90 interop.o -o fortran-smoke",
    "./fortran-smoke",
  ].join("\n");
}
export const FORTRAN_SMOKE_OUTPUT = /^fortran-spike-ok 42$/m;

/**
 * The guest Zig smoke project (sdk/zig/guest/smoke): a single-file build and a
 * `zig build` project, each linked through the guest SDK and run. Without
 * `zigBuild` only the single-file build runs (WebKit's native stack cannot
 * compile the build runner; docs/browser-support.md "Engine stack depth").
 */
export function zigSmokeProbe(repoRoot: string, zigBuild = true): string {
  const smoke = join(repoRoot, "sdk/zig/guest/smoke");
  return [
    "mkdir -p zig-smoke",
    "cd zig-smoke",
    ...["main.zig", "build.zig"].flatMap((name) =>
      heredoc(name, readFileSync(join(smoke, name), "utf8"), "KANDELO_ZIG_SOURCE")),
    "command -v zig",
    "zig version",
    "zig build-exe main.zig -femit-bin=main.wasm",
    "./main.wasm",
    ...(zigBuild ? ["zig build -j1", "./zig-out/bin/guest-zig-smoke.wasm"] : []),
    "cd ..",
  ].join("\n");
}
export const ZIG_SMOKE_OUTPUT = /^\/usr\/bin\/zig\n0\.17\.1\n(zig build inside Kandelo passed\n){2}/m;

/**
 * The guest Swift check (sdk/swift/test/guest-swift.ts): compile
 * sdk/swift/test/posix.swift with swift-frontend, link it with the guest C
 * driver and run it.
 */
export function swiftSmokeProbe(repoRoot: string): string {
  return [
    "mkdir -p swift-smoke",
    "cd swift-smoke",
    ...heredoc("posix.swift", readFileSync(join(repoRoot, "sdk/swift/test/posix.swift"), "utf8"), "KANDELO_SWIFT_SOURCE"),
    "swift-frontend --version",
    swiftCompileArgv("posix.swift", "posix.o", "posix").map(quote).join(" "),
    swiftLinkArgv(["posix.o"], "posix.wasm").map(quote).join(" "),
    "./posix.wasm",
    "cd ..",
  ].join("\n");
}
export const SWIFT_SMOKE_OUTPUT = [/Swift version 6\.4\.2/, /Target: wasm32-unknown-kandelo-musl/, /Swift ARC and POSIX pipe passed/];

/**
 * The guest D check (sdk/d/test/guest-dub.ts): LDC's binary128 compile-time
 * check, then DUB fetching, building, testing and running a project.
 */
export function dubSmokeProbe(repoRoot: string): string {
  const project = join(repoRoot, "sdk/d/test/dub-project");
  const files: string[] = [];
  const walk = (dir: string) => {
    for (const name of readdirSync(dir).sort()) {
      const path = join(dir, name);
      if (statSync(path).isDirectory()) walk(path);
      else files.push(path);
    }
  };
  walk(project);
  return [
    "mkdir -p d-smoke/source",
    "cd d-smoke",
    ...files.flatMap((path) =>
      heredoc(relative(project, path), readFileSync(path, "utf8"), "KANDELO_D_SOURCE")),
    ...heredoc("quad_precision.d", readFileSync(join(repoRoot, "sdk/d/test/quad_precision.d"), "utf8"), "KANDELO_D_SOURCE"),
    ...DUB_GUEST_STEPS.map((step) => step.argv.map(quote).join(" ")),
    ...DUB_GUEST_PROGRAMS.map((program) => `test -s ${quote(program.replace(/^\/work\//, ""))}`),
    "cd ..",
  ].join("\n");
}
export const DUB_SMOKE_OUTPUT = DUB_GUEST_STEPS.flatMap((step) => step.stdout === undefined ? [] : [step.stdout]);
