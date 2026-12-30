import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { normalizeImageOwnedLazyReference } from "../../host/src/vfs/vfs-asset-group-reference";
import { prepareXtask } from "../../host/src/shared/binary-resolver";
import {
  browserImportDemands,
  mergeDemands,
  hostProgramDemands,
  nodeRunnerDemands,
  nodeRunnerDemandsFromSource,
  unpublishedBinaryDemands,
  virtualModuleDemands,
} from "../../scripts/check-browser-binary-supply";
import { readLocalSupportedSet } from "../../scripts/local-supported-set.mjs";
import { readShellContents } from "../../images/vfs/lib/init/shell-manifest-files";

const repoRoot = resolve(import.meta.dirname, "../..");

/**
 * The browser app imports some package outputs directly. Nothing but those
 * imports declares that need (a VFS image's needs are its product's package
 * closure, which the planner enforces), so each import must be an output of a
 * package the supported set builds, and a default build selects those owners
 * beside the products. Otherwise the gap surfaces later as a skipped spec or a
 * runtime 404.
 */
describe("browser binary supply", () => {
  it("every browser import is produced by a supported package", () => {
    // The plan refuses an import that no supported package produces.
    const plan = JSON.parse(execFileSync(prepareXtask(repoRoot), [
      "local-build", "plan", "--set", join(repoRoot, "packages/sets/local-supported.toml"),
      "--status", "--json", "--product", "demanded",
    ], { cwd: repoRoot, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 }));
    expect(plan.nodes.map(({ node }: { node: string }) => node)).toContain("bash/wasm32");
  }, 180_000);

  it("resolves the shell's package-backed lazy executables to their published paths", () => {
    const { packages } = JSON.parse(
      readFileSync(join(repoRoot, "packages/registry/program-packages.json"), "utf8"),
    ) as { packages: Record<string, { arches: string[]; members: { mirrorPath: string }[] }> };
    const publishes = (name: string, path: string) =>
      packages[name]?.arches.some((arch) =>
        packages[name]!.members.some((member) => path === `programs/${arch}/${member.mirrorPath}`));
    const problems: string[] = [];
    for (const entry of readShellContents()) {
      if (entry.kind !== "node" || !entry.package ||
          !entry.lazyUrl?.startsWith("kandelo-lazy:programs/") || !entry.lazyUrl.endsWith(".wasm")) {
        continue;
      }
      const path = normalizeImageOwnedLazyReference(entry.lazyUrl).slice("assets/".length);
      if (!publishes(entry.package, path)) {
        problems.push(`${entry.path} expects ${entry.package} to publish ${path}`);
      }
    }
    expect(problems).toEqual([]);
  });

  it("collects the browser app's required imports, not local fixtures", () => {
    const binaries = browserImportDemands(repoRoot).map((demand) => demand.binary);
    // The exec test runner's /bin/sh is the image's Bash, not a separate dash.
    expect(binaries).toContain("programs/wasm32/bash/bash.wasm");
    expect(binaries).not.toContain("programs/wasm32/dash.wasm");
    // A local conformance fixture, not a package output.
    expect(binaries).not.toContain("programs/wasm32/fbtest.wasm");
    // The shell's lazy programs reach the browser through the image, not as
    // imports, so the browser app no longer names them.
    expect(binaries).not.toContain("programs/wasm32/termchat/termchat.wasm");
  });

  it("selects the Node runner's declared package artifact", () => {
    const binaries = nodeRunnerDemands(repoRoot).map((demand) => demand.binary);
    expect(binaries).not.toContain("programs/wasm32/spidermonkey-node/spidermonkey-node.wasm");
    expect(binaries).toContain("programs/wasm32/node.wasm");
    expect(binaries).not.toContain("programs/wasm32/echo.wasm");
    expect(hostProgramDemands(repoRoot).map((demand) => demand.binary)).toEqual(
      expect.arrayContaining(binaries),
    );
  });

  it("discovers new declarations without executing the Node CLI", () => {
    const source = `
      throw new Error("must never execute");
      // optionalBinary("programs/comment.wasm")
      const newer = optionalBinary("programs/new.wasm", "programs/wasm64/other.wasm");
      const local = snapshotOptionalBinaryWithFallback("examples/local.wasm", "programs/local.wasm");
    `;
    expect(nodeRunnerDemandsFromSource(source).map((demand) => demand.binary)).toEqual([
      "programs/wasm32/new.wasm", "programs/wasm64/other.wasm",
    ]);
    expect(() => nodeRunnerDemandsFromSource("const x = optionalBinary(path);")).toThrow("literal");
  });

  it("reads the products of a supported set", () => {
    const { activeProducts } = readLocalSupportedSet(`schema = 1
dependency_only = [
  "src-a", # a comment
  "src-b",
]

[[products]]
id = "browser-app"
package = "app-vfs"

[[exclusions]]
name = "gone"
reason = "deferred, see #1234" # a comment
optional = true
note = 'literal #string'
`);
    expect([...activeProducts]).toEqual(["browser-app"]);
  });

  it("reports a body every image references once, with all its consumers", () => {
    const merged = mergeDemands([
      { binary: "programs/wasm32/tmux.wasm", consumers: ["shell.kandelo-disk"], bytes: 10 },
      { binary: "programs/wasm32/tmux.wasm", consumers: ["lamp.kandelo-disk"], bytes: 10 },
      { binary: "programs/wasm32/tmux.wasm", consumers: ["stale.kandelo-disk"], bytes: 9 },
    ]);
    expect(merged).toEqual([
      { binary: "programs/wasm32/tmux.wasm", consumers: ["shell.kandelo-disk", "lamp.kandelo-disk"], bytes: 10 },
      { binary: "programs/wasm32/tmux.wasm", consumers: ["stale.kandelo-disk"], bytes: 9 },
    ]);
  });

  it("checks the published artifacts behind the browser's virtual modules", () => {
    expect(virtualModuleDemands().map((demand) => demand.binary).sort()).toEqual([
      "kandelo_gpu_executor32.wasm",
      "kandelo_image_module32.wasm",
      "kandelo_image_module_positioned32.wasm",
      "kernel.wasm",
      "programs/wasm32/rootfs.kandelo-disk",
    ]);
    expect(
      unpublishedBinaryDemands("/nonexistent-kandelo-root", [
        { binary: "kernel.wasm", consumers: ["browser @kernel-wasm module"] },
      ]),
    ).toEqual(["kernel.wasm: not published (needed by browser @kernel-wasm module)"]);
  });
});
