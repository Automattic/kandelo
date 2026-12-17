import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../../src/binary-resolver";
import { compileSdkFixture } from "../support/compile-sdk-fixture";

const source = new URL("signal-checkpoint.c", import.meta.url);
const translator = fileURLToPath(new URL("../../../sdk/bin/wasm32posix-shared-memory", import.meta.url));
export const signalCheckpointPrograms = ["ordinary32", "ordinary64", "grouped"] as const;
export const signalCheckpointMarkers = [
  "handler return PASS", "handler siglongjmp PASS", "handler fork child",
  "handler fork continuation PASS", "periodic ITIMER_REAL PASS", "busy default SIGALRM PASS",
  "busy SIGTERM resets handler PASS", "busy directed signal PASS", "busy SIGTSTP SIGCONT PASS",
  "busy directed signal remains pending on masked thread PASS", "SIGTSTP waits for sibling boundary PASS",
];

export async function signalCheckpointImage(): Promise<Uint8Array> {
  const image = KandeloImageFs.create(readFileSync(resolveBinary("kandelo_image_module32.wasm")));
  const fixtures: ReturnType<typeof compileSdkFixture>[] = [];
  try {
    const link = ["-Wl,--export=__kandelo_signal_safepoint"];
    const wasm32 = compileSdkFixture(source, link, { forkInstrument: true });
    fixtures.push(wasm32);
    const wasm64 = compileSdkFixture(source, link, { forkInstrument: true, arch: "wasm64" });
    fixtures.push(wasm64);
    const grouped = wasm32.programPath + ".grouped.wasm";
    execFileSync(translator, [wasm32.programPath, "-o", grouped], { stdio: "pipe" });

    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    for (const [index, path] of [wasm32.programPath, wasm64.programPath, grouped].entries()) {
      image.writeFile(`/bin/${signalCheckpointPrograms[index]}`, readFileSync(path), 0o755);
    }
    return await image.saveImage();
  } finally {
    image.reset();
    for (const fixture of fixtures) fixture.cleanup();
  }
}
