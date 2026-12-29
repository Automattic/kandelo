import { afterAll, describe, expect, it } from "vitest";
import { execFileSync, spawnSync } from "node:child_process";
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";

const repoRoot = resolve(import.meta.dirname, "../..");
const fixtureRoots: string[] = [];

afterAll(() => {
  for (const root of fixtureRoots) {
    rmSync(root, { recursive: true, force: true });
  }
});

describe("installed @kandelo/node package", () => {
  it("finds its own files by name", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-packed-host-"));
    fixtureRoots.push(root);
    const isolatedRepo = join(root, "source");
    const isolatedHost = join(isolatedRepo, "host");
    mkdirSync(isolatedHost, { recursive: true });
    for (const sources of ["src", "node/src", "web/src"]) {
      cpSync(join(repoRoot, "host", sources), join(isolatedHost, sources), {
        recursive: true,
      });
    }
    // The package prebuild verifies generated comparator bytes from its WAT
    // template. Preserve that source contract in the isolated build too.
    cpSync(join(repoRoot, "host", "scripts"), join(isolatedHost, "scripts"), {
      recursive: true,
    });
    for (const file of [
      "package-lock.json",
      "package.json",
      "tsconfig.json",
      "node/package.json",
      "node/tsconfig.json",
      "node/vite.config.ts",
    ]) {
      cpSync(join(repoRoot, "host", file), join(isolatedHost, file));
    }
    // The build generates the ABI constants unless they are current. Those just
    // copied are: Vitest's configuration sees to that before any test. Give the
    // build what it compares them with, so that it need not build xtask here.
    cpSync(join(repoRoot, "host", ".bindings-stamp"), join(isolatedHost, ".bindings-stamp"));
    for (const sources of ["crates", "libc", "tools"]) {
      symlinkSync(join(repoRoot, sources), join(isolatedRepo, sources), "dir");
    }
    symlinkSync(
      join(repoRoot, "host", "node_modules"),
      join(isolatedHost, "node_modules"),
      "dir",
    );
    for (const directory of ["packages", "web-libs"]) {
      symlinkSync(
        join(repoRoot, directory),
        join(isolatedRepo, directory),
        "dir",
      );
    }
    // WHY: Vite cleans its output directory before rebuilding. Vitest runs
    // files concurrently, so building in the checkout could temporarily
    // remove the worker entry used by an unrelated live Kandelo machine.
    execFileSync("npm", ["run", "build"], {
      cwd: isolatedHost,
      stdio: "pipe",
    });

    const staging = join(root, "staging");
    mkdirSync(join(staging, "wasm/programs"), { recursive: true });
    cpSync(join(isolatedHost, "node", "dist"), join(staging, "dist"), { recursive: true });
    cpSync(join(repoRoot, "host", "node", "package.json"), join(staging, "package.json"));
    writeFileSync(join(staging, "wasm/kernel.wasm"), "kernel");
    writeFileSync(join(staging, "wasm/programs/tool.zip"), "tool");

    const packed = JSON.parse(
      execFileSync("npm", ["pack", "--ignore-scripts", "--json"], {
        cwd: staging,
        encoding: "utf8",
      }),
    ) as Array<{ filename: string }>;
    const archive = join(staging, packed[0]!.filename);
    const consumer = join(root, "consumer");
    const modules = join(consumer, "node_modules");
    mkdirSync(join(modules, "@kandelo"), { recursive: true });
    execFileSync("tar", ["-xzf", archive], { cwd: root });
    cpSync(join(root, "package"), join(modules, "@kandelo", "node"), {
      recursive: true,
    });
    for (const dependency of ["fflate", "fzstd"]) {
      symlinkSync(
        join(repoRoot, "node_modules", dependency),
        join(modules, dependency),
        "dir",
      );
    }
    mkdirSync(join(modules, "@noble"));
    symlinkSync(
      join(repoRoot, "host", "node_modules", "@noble", "hashes"),
      join(modules, "@noble", "hashes"),
      "dir",
    );
    writeFileSync(
      join(consumer, "package.json"),
      '{"name":"isolated-host-consumer","private":true,"type":"module"}\n',
    );
    const installed = realpathSync(join(modules, "@kandelo", "node"));
    const result = spawnSync(process.execPath, ["--input-type=module", "-e", `
      import { BinaryNotFoundError, resolveBinary, tryResolveBinary, tryResolveBinarySet } from "@kandelo/node";
      const refused = (path) => {
        try { resolveBinary(path); } catch (error) { return error instanceof BinaryNotFoundError ? "missing" : "refused"; }
      };
      console.log(JSON.stringify([
        resolveBinary("kernel.wasm"),
        tryResolveBinarySet(["programs/tool.zip"]),
        tryResolveBinary("programs/none.zip"),
        refused("programs/none.zip"),
        refused("../package.json"),
      ]));
    `], {
      cwd: consumer,
      encoding: "utf8",
      // Installed lookups never run xtask.
      env: { ...process.env, WASM_POSIX_XTASK_BIN: join(root, "must-not-run-xtask") },
    });
    expect(result.status, result.stderr).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([
      join(installed, "wasm/kernel.wasm"),
      [join(installed, "wasm/programs/tool.zip")],
      null,
      "missing",
      "refused",
    ]);
  }, 120_000);
});
