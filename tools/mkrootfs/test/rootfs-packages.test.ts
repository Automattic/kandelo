import { parseManifest } from "../src/manifest.ts";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");

const supportablePosixUtilities = [
  "ar",
  "asa",
  "awk",
  "cal",
  "cflow",
  "cmp",
  "compress",
  "ctags",
  "cxref",
  "diff",
  "ed",
  "ex",
  "find",
  "fuser",
  "gencat",
  "getconf",
  "gettext",
  "iconv",
  "ipcrm",
  "ipcs",
  "lex",
  "locale",
  "logger",
  "man",
  "more",
  "msgfmt",
  "ngettext",
  "nm",
  "patch",
  "pax",
  "ps",
  "renice",
  "strings",
  "strip",
  "tabs",
  "tput",
  "uncompress",
  "uudecode",
  "uuencode",
  "what",
  "xargs",
  "xgettext",
  "yacc",
];

// Utilities a real package supplies (lex is flex, yacc is Berkeley yacc,
// patch is GNU patch, ps and renice are toybox's).
const existingPackageUtilities = new Set([
  "awk", "cmp", "diff", "find", "lex", "logger", "patch", "ps", "renice", "tabs", "tput", "xargs",
  "yacc",
]);

const entries = parseManifest(readFileSync(resolve(repoRoot, "images/rootfs/packages.kandelo-manifest"), "utf8"));
const nodes = entries.filter(entry => entry.kind === "node");

describe("rootfs package composition", () => {
  it("maps every supportable missing POSIX utility into the root VFS", () => {
    const installedPaths = new Set(nodes.map(entry => entry.path));
    const essential = new Set(["ed", "more", "ps"]);
    const missing = supportablePosixUtilities.filter(utility =>
      !installedPaths.has(`${essential.has(utility) ? "/bin" : "/usr/bin"}/${utility}`));
    expect(missing).toEqual([]);
  });

  it("declares posix-utils-lite outputs for every supportable utility not supplied by existing packages", () => {
    const rootfsPackage = readFileSync(resolve(repoRoot, "packages/registry/rootfs/package.toml"), "utf8");
    expect(rootfsPackage).toContain('"posix-utils-lite@0.1.0"');

    const litePackage = readFileSync(resolve(repoRoot, "packages/registry/posix-utils-lite/package.toml"), "utf8");
    const outputs = new Set([...litePackage.matchAll(/^\s*name\s*=\s*"([^"]+)"/gm)].map((match) => match[1]));
    outputs.delete("posix-utils-lite");

    const missing = supportablePosixUtilities
      .filter((utility) => !existingPackageUtilities.has(utility))
      .filter((utility) => !outputs.has(utility));

    expect(missing).toEqual([]);
  });

  it("installs yacc and lex from the real generators", () => {
    // posix-utils-lite's placeholders wrote a parser that parsed nothing and
    // reported success; the rootfs must not ship them again.
    expect(nodes.find(entry => entry.path === "/usr/bin/yacc")).toMatchObject({
      package: "byacc", artifact: "programs/wasm32/yacc.wasm",
    });
    expect(nodes.find(entry => entry.path === "/usr/bin/lex")).toMatchObject({
      package: "flex", target: "/usr/bin/flex",
    });
  });

  it("installs the process tools from toybox", () => {
    // posix-utils-lite's ps, pgrep and renice understood a few options each,
    // and there was no pkill, which Homebrew's `brew test` needs.
    for (const path of ["/bin/ps", "/usr/bin/pgrep", "/usr/bin/pkill", "/usr/bin/renice"]) {
      const name = path.slice(path.lastIndexOf("/") + 1);
      expect(nodes.find(entry => entry.path === path)).toMatchObject({
        package: "toybox", artifact: `programs/wasm32/toybox/${name}.wasm`,
      });
    }
  });

  it("installs patch from GNU patch", () => {
    // posix-utils-lite's placeholder printed `patching file X`, changed
    // nothing, and exited 0; the rootfs must not ship it again.
    expect(nodes.find(entry => entry.path === "/usr/bin/patch")).toMatchObject({
      package: "patch", artifact: "programs/wasm32/patch.wasm",
    });
  });
});
