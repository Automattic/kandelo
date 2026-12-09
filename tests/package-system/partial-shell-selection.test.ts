import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { composeSourceRootfsDemoConfig } from "../../images/vfs/scripts/build-source-rootfs-shell-image";
import {
  CANONICAL_SHELL_SELECTION,
  filterDemoConfigForSelection,
  partialShellSelection,
  readShellContractPackageNames,
  requireProfileRequirementsDeclared,
  selectionIncludes,
} from "../../images/vfs/scripts/shell-selection";
import {
  readOptionalShellPackages,
  SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS,
} from "../../images/vfs/scripts/shell-optional-packages";
import { SHELL_LAZY_ARCHIVE_SPECS } from "../../images/vfs/scripts/shell-lazy-archives";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseKandeloDemoConfig, type KandeloDemoConfig } from "../../web-libs/kandelo-session/src/demo-config";

const shellDir = new URL("../../packages/registry/shell/", import.meta.url);
const basePath = new URL("source-rootfs-shell-demo.json", shellDir).pathname;
const overlayPath = new URL("source-rootfs-shell-demo-profiles.json", shellDir).pathname;

function trackedShellConfig(): KandeloDemoConfig {
  const config = parseKandeloDemoConfig(
    new TextDecoder().decode(composeSourceRootfsDemoConfig(basePath, overlayPath)),
  );
  if (config === null) throw new Error("unparseable composed demo config");
  return config;
}

const BASE = ["rootfs", "bash", "coreutils", "ncurses", "ca-certificates"];

describe("shell selection", () => {
  it("includes everything canonically and only named packages partially", () => {
    expect(selectionIncludes(CANONICAL_SHELL_SELECTION, "ffmpeg")).toBe(true);
    expect(selectionIncludes(CANONICAL_SHELL_SELECTION, "coreutils")).toBe(true);
    expect(selectionIncludes(CANONICAL_SHELL_SELECTION, "wayland-demo")).toBe(false);
    expect(selectionIncludes(CANONICAL_SHELL_SELECTION, "quickshell")).toBe(false);
    const partial = partialShellSelection([...BASE, "fbdoom"]);
    expect(selectionIncludes(partial, "fbdoom")).toBe(true);
    expect(selectionIncludes(partial, "ffmpeg")).toBe(false);
  });

  it("keeps every profile for the canonical selection", () => {
    const config = trackedShellConfig();
    const result = filterDemoConfigForSelection(config, CANONICAL_SHELL_SELECTION);
    expect(result.config).toEqual(config);
    expect(result.excluded).toEqual([]);
    expect(result.included.sort()).toEqual(Object.keys(config.profiles ?? {}).sort());
  });

  it("keeps only the base shell profile for the base selection", () => {
    const result = filterDemoConfigForSelection(trackedShellConfig(), partialShellSelection(BASE));
    expect(result.included).toEqual(["shell"]);
    expect(Object.keys(result.config.profiles ?? {})).toEqual(["shell"]);
    expect(result.config.defaultProfile).toBe("shell");
    expect(result.excluded).toContainEqual({ profile: "doom", missing: ["fbdoom"] });
  });

  it("keeps a profile once its packages are selected", () => {
    const result = filterDemoConfigForSelection(
      trackedShellConfig(),
      partialShellSelection([...BASE, "fbdoom"]),
    );
    expect(result.included.sort()).toEqual(["doom", "shell"]);
  });

  it("names the runtime helpers a named package's activity still needs", () => {
    const result = filterDemoConfigForSelection(
      trackedShellConfig(),
      partialShellSelection([...BASE, "scummvm"]),
    );
    expect(result.included).not.toContain("scummvm");
    expect(result.excluded).toContainEqual({ profile: "scummvm", missing: ["curl", "unzip", "python-browser-bundle"] });
  });

  it("keeps DOS games only with its launcher and import tools", () => {
    const config = trackedShellConfig();
    const engineOnly = filterDemoConfigForSelection(config, partialShellSelection([...BASE, "dosbox-pure"]));
    expect(engineOnly.excluded).toContainEqual({ profile: "dos-games", missing: ["curl", "unzip", "python-browser-bundle"] });
    const complete = filterDemoConfigForSelection(config,
      partialShellSelection([...BASE, "dosbox-pure", "curl", "unzip", "python-browser-bundle"]));
    expect(complete.included.sort()).toEqual(["dos-games", "shell"]);
  });

  it("requires every declared requirement to be a shell package", () => {
    const names = readShellContractPackageNames();
    expect(() => requireProfileRequirementsDeclared(trackedShellConfig(), names)).not.toThrow();
    const config = trackedShellConfig();
    config.profiles!.doom.requires = ["not-a-shell-package"];
    expect(() => requireProfileRequirementsDeclared(config, names))
      .toThrow(/doom requires not-a-shell-package, which is not a shell package/);
  });

  it("reads the shell contract's package names", () => {
    const names = readShellContractPackageNames();
    expect(names.has("rootfs")).toBe(true);
    expect(names.has("tmux")).toBe(true);
    expect(names.has("flang-browser-bundle")).toBe(false);
  });
});

describe("optional shell packages", () => {
  const contract = readShellContractPackageNames();

  it("stay out of the canonical shell and its contract", () => {
    expect(SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS.length).toBeGreaterThan(0);
    for (const spec of SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS) {
      expect(contract.has(spec.dependency), spec.dependency).toBe(false);
      expect(selectionIncludes(CANONICAL_SHELL_SELECTION, spec.dependency)).toBe(false);
      expect(selectionIncludes(partialShellSelection([...BASE, spec.dependency]), spec.dependency)).toBe(true);
    }
  });

  it("do not collide with the shell's own archives", () => {
    const ids = new Set(SHELL_LAZY_ARCHIVE_SPECS.map(({ id }) => id));
    const urls = new Set(SHELL_LAZY_ARCHIVE_SPECS.map(({ archiveUrl }) => archiveUrl));
    for (const spec of SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS) {
      expect(ids.has(spec.id), spec.id).toBe(false);
      expect(urls.has(spec.archiveUrl), spec.archiveUrl).toBe(false);
      expect(spec.archiveUrl).toBe(`kandelo-lazy:${spec.resolverPath}`);
    }
  });

  it("require only shell packages at run time", () => {
    for (const spec of SHELL_OPTIONAL_LAZY_ARCHIVE_SPECS) {
      for (const dependency of spec.requires) {
        expect(contract.has(dependency), `${spec.dependency} requires ${dependency}`).toBe(true);
      }
    }
  });

  it("refuses malformed entries", () => {
    const dir = mkdtempSync(join(tmpdir(), "optional-shell-packages-"));
    const path = join(dir, "optional-packages.json");
    const entry = {
      name: "example-bundle", role: "lazy-archive", id: "example",
      resolverPath: "programs/wasm32/example.zip", mountPrefix: "/usr/",
      requiredMember: "bin/example", requires: [],
    };
    writeFileSync(path, JSON.stringify({ schema: 1, packages: [entry] }));
    expect(readOptionalShellPackages(path)[0]).toMatchObject({ dependency: "example-bundle", id: "example" });
    for (const bad of [
      { ...entry, role: "lazy-file" },
      { ...entry, mountPrefix: "usr" },
      { ...entry, requiredMember: "/bin/example" },
      { ...entry, extra: true },
      { ...entry, requires: ["Bad Name"] },
    ]) {
      writeFileSync(path, JSON.stringify({ schema: 1, packages: [bad] }));
      expect(() => readOptionalShellPackages(path)).toThrow(/invalid optional shell package entry/);
    }
    writeFileSync(path, JSON.stringify({ schema: 1, packages: [entry, entry] }));
    expect(() => readOptionalShellPackages(path)).toThrow(/invalid optional shell package entry/);
  });
});
