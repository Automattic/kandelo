import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import type { ActiveComputer } from "../../../../../web-libs/kandelo-session/src/kernel-host";
import { localDependency } from "./activity-dependencies";

const bytes = new TextEncoder().encode("game data");
const expected = { size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") };
const host = (readFile: () => Promise<Uint8Array>) => ({
  readVfsDir: async () => [{ name: "data", mode: 0o100644, size: bytes.length, uid: 0, gid: 0 }], readFile,
}) as unknown as ActiveComputer;

test("an installed copy is used only when its bytes can be read and match", async () => {
  assert.deepEqual(await localDependency(host(async () => bytes), "/usr/share/data", expected), bytes);
  assert.equal(await localDependency(host(async () => bytes), "/usr/share/other", expected), null);
  assert.equal(await localDependency(host(async () => new Uint8Array(bytes.length)), "/usr/share/data", expected), null);
  // A file of the image that is still at its web address, and no network.
  assert.equal(await localDependency(host(async () => { throw new Error("EIO"); }), "/usr/share/data", expected), null);
});
