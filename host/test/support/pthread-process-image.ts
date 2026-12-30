import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { ensureDirRecursive } from "../../../images/vfs/scripts/vfs-image-helpers";
import { sharedMemoryProgramPath } from "../../src/program/shared-memory-program";
import { compileSdkFixture, stampFixtureAbiContract } from "./compile-sdk-fixture";

export const PTHREAD_PROGRAM = "/bin/probe";
// Develop admits grouped side modules only at these installed library paths.
export const PTHREAD_LIBRARY = "/usr/lib/libnode-amaro.so";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const sdk = (tool: string, args: string[]) =>
  execFileSync(join(root, "sdk/bin", tool), args, { cwd: root, stdio: "pipe" });

function install(
  fs: KandeloImageFs, path: string, file: string, grouped: boolean, sideModule = false,
): void {
  const bytes = readFileSync(file);
  ensureDirRecursive(fs, dirname(path));
  fs.writeFile(path, bytes, 0o755);
  if (grouped) {
    const output = file + ".grouped";
    sdk("wasm32-kandelo-shared-memory", [
      ...(sideModule ? ["--side-module"] : []), file, "-o", output,
    ]);
    const variant = sharedMemoryProgramPath(createHash("sha256").update(bytes).digest("hex"));
    ensureDirRecursive(fs, dirname(variant));
    fs.writeFile(variant, readFileSync(output), 0o755);
  }
}

export async function pthreadProcessImage(
  source: "pthread-dlopen" | "pthread-fork-stdout", grouped: boolean,
): Promise<Uint8Array> {
  const fixture = compileSdkFixture(
    new URL(`../fixtures/${source}.c`, import.meta.url),
    source === "pthread-dlopen" ? ["-ldl"] : [],
    { forkInstrument: true },
  );
  let fs: KandeloImageFs | undefined;
  try {
    fs = KandeloImageFs.create();
    install(fs, PTHREAD_PROGRAM, fixture.programPath, grouped);
    if (source === "pthread-dlopen") {
      const library = join(dirname(fixture.programPath), "probe.so");
      sdk("wasm32-kandelo-cc", [
        "-shared", "-fPIC", "-O2", "-Wl,--export=__tls_base",
        fileURLToPath(new URL("../fixtures/pthread-dlopen-lib.c", import.meta.url)),
        "-o", library + ".linked",
      ]);
      execFileSync("bash", [
        join(root, "scripts/run-wasm-fork-instrument.sh"),
        "--entry", "env.fork", library + ".linked", "-o", library,
      ], { cwd: root, stdio: "pipe" });
      stampFixtureAbiContract(library);
      install(fs, PTHREAD_LIBRARY, library, grouped, true);
    }
    return await fs.saveImage();
  } finally {
    fs?.reset();
    fixture.cleanup();
  }
}
