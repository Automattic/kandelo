/**
 * zlib's own programs, linked by zlib's own Makefile against a shared zlib
 * (packages/registry/zlib-shared).
 *
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { SharedLibraryMachine } from "../../test/support/shared-library-machine";

const root = resolve(__dirname, "../../..");
const output = (name: string): string => {
  const path = execFileSync("cargo", [
    "xtask", "build-deps", "--arch", "wasm32", "output-path", "zlib-shared", name,
  ], { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
  return resolveBinary(`programs/wasm32/${path}`);
};

describe("programs linked against a shared zlib", () => {
  let machine: SharedLibraryMachine | undefined;
  afterEach(() => machine?.destroy());

  it("pass zlib's own checks and share one compiled library", { timeout: 60_000 }, async () => {
    machine = await SharedLibraryMachine.boot({
      "/usr/bin/examplesh": output("examplesh.wasm"),
      "/usr/bin/minigzipsh": output("minigzipsh.wasm"),
      "/usr/lib/libz.so.1": output("libz.so"),
      "/data/text": new TextEncoder().encode("hello world\n".repeat(5000)),
    });
    const example = await machine.run("/usr/bin/examplesh", ["examplesh", "/tmp/example.gz"]);
    expect(example, JSON.stringify(example)).toMatchObject({ exitCode: 0, stderr: "" });
    expect(example.stdout).toContain("zlib version 1.3.1 = 0x1310");
    expect(example.stdout).toContain("inflate with dictionary: hello, hello!");

    // Compress and restore a file.
    const text = await machine.host.readFileFromVfs("/data/text");
    expect((await machine.run("/usr/bin/minigzipsh", ["minigzipsh", "/data/text"])).exitCode).toBe(0);
    const compressed = await machine.host.readFileFromVfs("/data/text.gz");
    expect([...compressed!.subarray(0, 2)]).toEqual([0x1f, 0x8b]);
    expect(compressed!.byteLength).toBeLessThan(text!.byteLength / 50);
    expect((await machine.run("/usr/bin/minigzipsh", ["minigzipsh", "-d", "/data/text.gz"])).exitCode).toBe(0);
    expect(await machine.host.readFileFromVfs("/data/text")).toEqual(text);
    expect(await machine.libraries()).toEqual({ compiles: 1, live: 1 });
  });
});
