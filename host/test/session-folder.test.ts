import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputerInternals } from "../src/owner/node/computer";

let parent: string;
beforeEach(() => {
  parent = mkdtempSync(join(tmpdir(), "session-folder-"));
  mkdirSync(join(parent, "tmp"));
  // The kernel's Worker gets a copy of this thread's environment.
  vi.stubEnv("TMPDIR", join(parent, "tmp"));
});
afterEach(() => {
  vi.unstubAllEnvs();
  rmSync(parent, { recursive: true, force: true });
});

function image(): Uint8Array {
  const fs = KandeloImageFs.create();
  for (const directory of ["/tmp", "/seed"]) fs.mkdir(directory, 0o755);
  return fs.exportImage();
}
const folders = () => readdirSync(join(parent, "tmp")).filter((name) => name.startsWith("wasm-posix-session-"));

// What a killed process leaves behind is what is there while it runs.
it.each([["an unsaved", false], ["a saved", true]])("%s computer that runs has no folder of its own", async (_kind, saved) => {
  const computer = new NodeComputerInternals({});
  await computer.start({ from: image(), savedComputer: saved ? { name: join(parent, "disk") } : undefined });
  try {
    expect(folders()).toEqual([]);
  } finally {
    await computer.destroy();
  }
});

it("copies of seed trees have one, until the computer is destroyed", async () => {
  mkdirSync(join(parent, "tree"));
  writeFileSync(join(parent, "tree", "file"), "text");
  const computer = new NodeComputerInternals({ sessionSeedTrees: [{ sourcePath: join(parent, "tree"), destinationPath: "/seed" }] });
  await computer.start({ from: image() });
  try {
    expect(folders()).toHaveLength(1);
  } finally {
    await computer.destroy();
  }
  expect(folders()).toEqual([]);
});
