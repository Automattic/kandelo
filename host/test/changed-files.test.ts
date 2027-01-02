/**
 * The listing of a folder says which entries a computer changed since it was
 * made of its image. `crates/runtime-core/src/rootfs/tests/image_note.rs` has
 * the rules; this follows the answer through the host to its caller.
 *
 * WHY TypeScript: it calls the Node host's own API.
 */
import { existsSync } from "node:fs";
import { join } from "node:path";
import { expect, it } from "vitest";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { SharedLibraryComputer } from "./support/shared-library-computer";
import { internals } from "../src/owner/internals";

const ready = tryResolveBinary("kernel.wasm") !== null
  && existsSync(join(import.meta.dirname, "../../local-binaries/kandelo_image_module32.wasm"));

it.skipIf(!ready)("tells what a computer changed from what came with its image", async () => {
  const text = (value: string) => new TextEncoder().encode(value);
  const computer = await SharedLibraryComputer.boot({ "/home/kept": text("a"), "/home/written": text("b"), "/srv/old": text("c") });
  const changed = async (path: string, madeAt?: number) =>
    Object.fromEntries((await internals(computer.host).readDirFromVfs(path, madeAt))!.map((entry) => [entry.name, entry.changed]));
  try {
    expect(await changed("/home")).toEqual({ kept: false, written: false });
    await computer.host.writeFileToVfs("/home/written", text("b"));
    await computer.host.writeFileToVfs("/home/new", text("d"));
    expect(await changed("/home")).toEqual({ kept: false, written: true, new: true });
    expect(await changed("/")).toMatchObject({ home: true, srv: false });
    // This disk says itself what the image had, so the time does not matter.
    expect(await changed("/home", Date.now() + 3_600_000)).toEqual({ kept: false, written: true, new: true });
  } finally {
    await computer.destroy();
  }
});
