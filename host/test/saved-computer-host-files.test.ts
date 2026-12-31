import { copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { persistentBaseFixture } from "./fixtures/persistent-base-image";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";

const kernelPath = resolveBinary("kernel.wasm");

/** Copy the disk of `computer` while it is used, as a crash would leave it. */
function copyComputer(directory: string, computer: string, copy: string): void {
  for (const name of readdirSync(directory)) {
    if (name.startsWith(`${computer}.`) && !name.endsWith(".lock")) {
      copyFileSync(join(directory, name), join(directory, copy + name.slice(computer.length)));
    }
  }
}

async function boot(path: string, journal: string, requireExisting = false): Promise<NodeComputer> {
  const host = new NodeComputer();
  try {
    const kernel = readFileSync(kernelPath);
    await host.start({
      from: { file: path },
      kernel: kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength) as ArrayBuffer,
      savedComputer: { name: journal, mustExist: requireExisting },
    });
    return host;
  } catch (error) {
    await host.destroy();
    throw error;
  }
}

describe("files that the host writes on a saved computer", () => {
  it("are there after a restart, in directories that keep their owners", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-persistent-homes-"));
    const paths = ["/home/maker/state", "/root/state", "/srv/state"];
    try {
      const { path } = await persistentBaseFixture(directory);
      const journal = join(directory, "computer");
      const committed = join(directory, "committed");
      const first = await boot(path, journal);
      try {
        for (const target of paths) await first.writeFileToVfs(target, new TextEncoder().encode(target), 0o600);
        copyComputer(directory, "computer", "committed");
      } finally { await first.destroy(); }
      const reopened = await boot(path, committed, true);
      try {
        for (const target of paths) expect(new TextDecoder().decode((await reopened.readFileFromVfs(target))!)).toBe(target);
        expect((await internals(reopened).statVfsPath("/home/maker"))!.uid).toBe(1000);
        expect((await internals(reopened).statVfsPath("/root"))!.mode & 0o7777).toBe(0o700);
      } finally { await reopened.destroy(); }
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 90000);

  it.each([0, 17, 4196020])("are durable before shutdown (%i bytes)", async length => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-host-file-publication-"));
    const journal = join(directory, "computer");
    const committedJournal = join(directory, "committed");
    const bytes = Uint8Array.from({ length }, (_, offset) => (offset * 17 + Math.floor(offset / 4096)) & 255);
    const digest = createHash("sha256").update(bytes).digest("hex");
    try {
      const { path } = await persistentBaseFixture(directory, 0, undefined, 64 * 1024 * 1024);
      const first = await boot(path, journal);
      try {
        await first.writeFileToVfs("/published", bytes, 0o640);
        expect(createHash("sha256").update((await first.readFileFromVfs("/published"))!).digest("hex")).toBe(digest);
        copyComputer(directory, "computer", "committed");
      } finally { await first.destroy(); }
      const reopened = await boot(path, committedJournal, true);
      try {
        const actual = await reopened.readFileFromVfs("/published");
        expect(actual?.byteLength).toBe(length);
        expect(createHash("sha256").update(actual!).digest("hex")).toBe(digest);
        expect((await internals(reopened).statVfsPath("/published"))!.mode & 0o7777).toBe(0o640);
      } finally { await reopened.destroy(); }
    } finally { rmSync(directory, { recursive: true, force: true }); }
  }, 90000);

});
