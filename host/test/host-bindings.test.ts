import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  ensureHostBindings,
  HOST_BINDING_SOURCES,
  HOST_BINDINGS,
  hostBindingsAreCurrent,
} from "../scripts/ensure-bindings.mjs";

const repoRoot = resolve(import.meta.dirname, "../..");
const read = (path: string) => readFileSync(join(repoRoot, path), "utf8");

describe("generated host constants", () => {
  const roots: string[] = [];
  const givenXtask = process.env.WASM_POSIX_XTASK_BIN;
  afterEach(() => {
    if (givenXtask === undefined) delete process.env.WASM_POSIX_XTASK_BIN;
    else process.env.WASM_POSIX_XTASK_BIN = givenXtask;
    for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
  });

  /** A small checkout whose xtask copies one source into each output. */
  function checkout(): string {
    const root = mkdtempSync(join(tmpdir(), "host-bindings-"));
    roots.push(root);
    for (const source of HOST_BINDING_SOURCES) {
      const file = join(root, source.endsWith(".rs") ? source : `${source}/lib.rs`);
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, "one");
    }
    mkdirSync(join(root, "host/src/generated"), { recursive: true });
    mkdirSync(join(root, "scripts"));
    cpSync(join(repoRoot, "scripts/prepare-xtask.sh"), join(root, "scripts/prepare-xtask.sh"));
    writeFileSync(join(root, "xtask"), `#!/bin/bash
set -e
[ "$1" = host-bindings ]
echo run >> runs
for output in ${HOST_BINDINGS.join(" ")}; do cp crates/shared/src/lib.rs "$output"; done
`, { mode: 0o755 });
    process.env.WASM_POSIX_XTASK_BIN = "xtask";
    return root;
  }

  it("generates missing, edited and outdated files, and nothing else", () => {
    const root = checkout();
    const runs = () => readFileSync(join(root, "runs"), "utf8").trim().split("\n").length;
    const outputs = () => HOST_BINDINGS.map(path => readFileSync(join(root, path), "utf8"));

    ensureHostBindings(root);
    expect(outputs()).toEqual(["one", "one"]);
    ensureHostBindings(root);
    expect(runs()).toBe(1);

    writeFileSync(join(root, "crates/shared/src/lib.rs"), "two");
    ensureHostBindings(root);
    expect(outputs()).toEqual(["two", "two"]);

    writeFileSync(join(root, HOST_BINDINGS[0]!), "edited");
    ensureHostBindings(root);
    expect(outputs()).toEqual(["two", "two"]);
    expect(runs()).toBe(3);
  });

  it("reports a generator that fails", () => {
    const root = checkout();
    writeFileSync(join(root, "xtask"), "#!/bin/bash\nexit 7\n", { mode: 0o755 });
    expect(() => ensureHostBindings(root)).toThrow(/exited with 7.*Rust toolchain/s);
    expect(hostBindingsAreCurrent(root)).toBe(false);
  });

  it("watches every crate the generator reads", () => {
    // Crate names as Rust paths spell them, from the generator's own source.
    const directories: Record<string, string> = {
      wasm_posix_shared: "crates/shared/src",
      wasm_posix_program_abi: "crates/program-abi/src",
      runtime_core: "crates/runtime-core/src",
      kgpu_stream: "crates/kgpu-stream/src",
    };
    const manifest = read("tools/xtask/Cargo.toml");
    const workspaceCrates = [...manifest.matchAll(/^([\w-]+) = \{ path = "\.\.\/\.\.\/crates\//gm)]
      .map(match => match[1]!.replaceAll("-", "_"));
    expect(workspaceCrates).toContain("wasm_posix_shared");
    for (const file of ["dump_abi", "program_extensions", "host_bindings"]) {
      const code = read(`tools/xtask/src/${file}.rs`).replace(/\/\/.*$/gm, "");
      for (const crate of workspaceCrates.filter(name => new RegExp(`\\b${name}(::|\\b as )`).test(code))) {
        expect(HOST_BINDING_SOURCES, `${file}.rs uses ${crate}`).toContain(directories[crate]);
      }
    }
  });
});
