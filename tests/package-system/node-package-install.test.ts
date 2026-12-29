import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";

const repoRoot = resolve(import.meta.dirname, "../..");
const helloWasm = join(repoRoot, "examples", "hello.wasm");

const bootScript = `
import { readFileSync } from "node:fs";
import { NodeKernelHost } from "@kandelo/node";

const output = [];
const host = new NodeKernelHost({
  onStdout: (_pid, data) => output.push(Buffer.from(data).toString()),
});
await host.init();
const bytes = readFileSync(new URL("./hello.wasm", import.meta.url));
const exit = await host.spawn(
  bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
  ["hello"],
);
await host.destroy();
process.stdout.write(JSON.stringify({ exit, output: output.join("") }));
`;

let root: string;

beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), "kandelo-node-package-"));
  execFileSync("npm", ["pack", "--pack-destination", root], {
    cwd: join(repoRoot, "host", "node"),
    stdio: "pipe",
  });
  const [tarball] = readdirSync(root).filter((name) => name.endsWith(".tgz"));
  writeFileSync(
    join(root, "package.json"),
    JSON.stringify({ name: "foo", private: true, type: "module" }),
  );
  execFileSync(
    "npm",
    ["install", "--prefer-offline", "--no-audit", "--no-fund", join(root, tarball)],
    { cwd: root, stdio: "pipe" },
  );
  cpSync(helloWasm, join(root, "hello.wasm"));
  writeFileSync(join(root, "boot.mjs"), bootScript);
}, 600_000);

afterAll(() => {
  rmSync(root, { recursive: true, force: true });
});

describe("installed @kandelo/node package", () => {
  it("runs a guest program with the packaged kernel", () => {
    const result = JSON.parse(
      execFileSync(process.execPath, ["boot.mjs"], { cwd: root, encoding: "utf8" }),
    );

    expect(result).toEqual({ exit: 0, output: "Hello from musl on kandelo!\n" });
  });

  it("loads through require", () => {
    const kind = execFileSync(
      process.execPath,
      ["-e", 'process.stdout.write(typeof require("@kandelo/node").NodeKernelHost)'],
      { cwd: root, encoding: "utf8" },
    );

    expect(kind).toBe("function");
  });

  it("resolves each exported path", () => {
    const resolved = execFileSync(
      process.execPath,
      [
        "-e",
        `const paths = Object.keys(require("@kandelo/node/package.json").exports);
         for (const path of paths) require.resolve("@kandelo/node" + path.slice(1));
         process.stdout.write(JSON.stringify(paths));`,
      ],
      { cwd: root, encoding: "utf8" },
    );

    expect(JSON.parse(resolved)).toEqual([".", "./vfs", "./networking", "./kernel.wasm", "./package.json"]);
  });
});
