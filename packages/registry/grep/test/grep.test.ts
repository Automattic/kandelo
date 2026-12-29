/**
 * Tests for GNU grep running on the kandelo.
 */
import { readFileSync } from "node:fs";
import { describe, it, expect } from "vitest";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";
import { tryResolveBinary } from "../../../../host/src/binary-resolver";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";

const grepBinary = tryResolveBinary("programs/grep/grep.wasm");

const rootfs = tryResolveBinary("programs/rootfs.kandelo-disk");

const hasGrep = !!grepBinary;

describe.skipIf(!hasGrep)("GNU grep", () => {
  it("matches a simple pattern", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "hello"],
      stdin: "hello world\ngoodbye world\nhello again\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("hello world\nhello again\n");
  });

  it("returns 1 when no match", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "xyz"],
      stdin: "hello world\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(1);
    expect(result.stdout).toBe("");
  });

  it("supports -i for case insensitive", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "-i", "hello"],
      stdin: "HELLO world\nhello again\nGoodbye\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("HELLO world\nhello again\n");
  });

  it("supports -c for count", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "-c", "a"],
      stdin: "apple\nbanana\ncherry\navocado\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout.trim()).toBe("3");
  });

  it("supports -v for inverted match", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "-v", "bad"],
      stdin: "good\nbad\ngreat\nbad news\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("good\ngreat\n");
  });

  it("supports -n for line numbers", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "-n", "match"],
      stdin: "no\nmatch here\nno\nmatch again\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("2:match here\n4:match again\n");
  });

  it("supports basic regex", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "^[0-9]"],
      stdin: "123 numbers\nabc letters\n456 more\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("123 numbers\n456 more\n");
  });

  it("supports -E for extended regex", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "-E", "(cat|dog)"],
      stdin: "I have a cat\nI have a bird\nI have a dog\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("I have a cat\nI have a dog\n");
  });

  it("supports -w for word match", async () => {
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "-w", "in"],
      stdin: "in the beginning\nfind it\nit is in here\n",
      timeout: 10_000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("in the beginning\nit is in here\n");
  });
});

describe.skipIf(!rootfs)("egrep and fgrep in the base system", () => {
  it.each([
    ["egrep", "a(b|c)", "abd\nacd\n"],
    ["fgrep", "a.d", "a.d\n"],
  ])("%s reads its pattern as its name says", async (name, pattern, expected) => {
    let output = "";
    const append = (_pid: number, data: Uint8Array) => {
      output += new TextDecoder().decode(data);
    };
    const host = new NodeKernelHost({
      rootfsImage: new Uint8Array(readFileSync(rootfs!)),
      onStdout: append,
      onStderr: append,
    });
    await host.init();
    try {
      const program = await host.spawnFromVfs(`/bin/${name}`, [name, pattern], {
        stdin: new TextEncoder().encode("abd\nacd\na.d\n"),
        env: ["PATH=/usr/bin:/bin"],
      });
      expect(await program.exit, output).toBe(0);
      expect(output).toBe(expected);
    } finally {
      await host.destroy();
    }
  }, 60_000);
});
