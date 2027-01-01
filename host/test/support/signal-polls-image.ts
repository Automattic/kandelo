import { readFileSync } from "node:fs";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { compileSdkFixture, createGroupedSdkFixtures } from "./compile-sdk-fixture";
import { pathOf } from "./signal-polls";

const source = new URL("../fixtures/signal-polls.c", import.meta.url);
const flags = ["-fkandelo-signal-polls"];

/** An image with fixtures/signal-polls.c for each layout. */
export async function signalPollsImage(): Promise<Uint8Array> {
  const memory32 = createGroupedSdkFixtures();
  let memory64: ReturnType<typeof compileSdkFixture> | undefined;
  const image = KandeloImageFs.create();
  try {
    const { ordinaryBytes, groupedBytes } = memory32.build(source, flags);
    memory64 = compileSdkFixture(source, flags, { forkInstrument: true, arch: "wasm64" });
    image.mkdir("/tmp", 0o1777);
    image.mkdir("/bin", 0o755);
    image.writeFile(pathOf("memory32"), ordinaryBytes, 0o755);
    image.writeFile(pathOf("memory64"), readFileSync(memory64.programPath), 0o755);
    image.writeFile(pathOf("grouped"), groupedBytes, 0o755);
    return await image.saveImage();
  } finally {
    image.reset();
    memory32.cleanup();
    memory64?.cleanup();
  }
}
