// A guest image with the Swift compiler, its standard library and the
// Kandelo C/C++ SDK, shared by the Node.js and browser guest Swift tests.
// The swift package (sdk/swift/build-guest.sh) builds the compiler and
// swift-browser-bundle stages it as swift.zip, which the image mounts at /usr
// as a lazy archive.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { extractZipEntry, parseZipCentralDirectory } from "../../../images/vfs/lib/zip";

const repoFile = (path: string) => new URL(`../../../${path}`, import.meta.url);

export const swiftCompilerEnv = ["HOME=/home/maker", "TMPDIR=/tmp", "PATH=/usr/bin:/bin"];
export const swiftStaticDir = "/usr/lib/swift_static/kandelo";
const targetArgs = readFileSync(repoFile("sdk/swift/swiftc-target.args"), "utf8").trim().split("\n");

/** Compile one Swift file to an object with the guest swift-frontend. */
export function swiftCompileArgv(source: string, object: string, moduleName: string): string[] {
  return [
    "swift-frontend", "-frontend", "-c", "-primary-file", source, "-o", object,
    "-module-name", moduleName, "-parse-as-library",
    "-target", "wasm32-unknown-kandelo-musl",
    "-sdk", "/usr/lib/kandelo/wasm32posix/sysroot", "-resource-dir", "/usr/lib/swift",
    "-disable-implicit-concurrency-module-import",
    "-disable-implicit-string-processing-module-import",
    ...targetArgs,
  ];
}

/** Link Swift objects into a Kandelo executable with the guest C driver. */
export function swiftLinkArgv(objects: string[], output: string): string[] {
  return [
    "wasm32posix-cc", "-pthread", "-o", output, ...objects,
    `${swiftStaticDir}/wasm32/swiftrt.o`, `-L${swiftStaticDir}`,
    `@${swiftStaticDir}/static-executable-args.lnk`,
  ];
}

export async function createSwiftCompilerImage(
  swift: Uint8Array, sdk: Uint8Array, instrumenter: Uint8Array,
  extraFiles: Array<{ path: string; bytes: Uint8Array; mode: number }> = [],
) {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(4 * 1024 ** 3);
  for (const path of ["/usr", "/usr/bin", "/home", "/home/maker", "/tmp"]) {
    fs.mkdir(path, path === "/tmp" ? 0o1777 : 0o755);
  }
  fs.chown("/home/maker", 1000, 1000);
  fs.writeFile("/home/maker/posix.swift", readFileSync(repoFile("sdk/swift/test/posix.swift")), 0o644);
  fs.chown("/home/maker/posix.swift", 1000, 1000);
  for (const file of extraFiles) fs.writeFile(file.path, file.bytes, file.mode);
  const assets = [
    { url: "https://swift.kandelo.invalid/wasm-fork-instrument.wasm", bytes: instrumenter },
    { url: "https://swift.kandelo.invalid/swift.zip", bytes: swift },
    { url: "https://swift.kandelo.invalid/kandelo-sdk.zip", bytes: sdk },
  ].map(asset => ({ ...asset, size: asset.bytes.byteLength,
    sha256: createHash("sha256").update(asset.bytes).digest("hex") }));
  const [fork] = assets;
  fs.registerLazyFile("/usr/bin/wasm-fork-instrument", fork!.url, fork!.size, 0o755, fork!.sha256);
  for (const asset of assets.slice(1)) {
    const entries = parseZipCentralDirectory(asset.bytes);
    const symlinkTargets = new Map<string, string>(entries.filter(entry => entry.isSymlink).map(entry =>
      [entry.fileName, new TextDecoder("utf-8", { fatal: true }).decode(extractZipEntry(asset.bytes, entry))]));
    fs.registerLazyArchive({ url: asset.url, mountPrefix: "/usr", entries, symlinkTargets,
      integrity: { sha256: asset.sha256, bytes: asset.size } });
  }
  return { image: await fs.saveImage(), assets };
}
