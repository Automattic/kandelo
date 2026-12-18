import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  CANONICAL_SHELL_SELECTION,
  partialShellSelection,
  readShellContractPackageNames,
  requireProfileRequirementsDeclared,
  selectionIncludes,
} from "../../images/vfs/scripts/shell-selection";
import {
  parseKandeloDemoConfig,
  resolveDemoRequires,
  type KandeloDemoConfig,
} from "../../web-libs/kandelo-session/src/demo-config";

const shellDir = new URL("../../packages/registry/shell/", import.meta.url);
const basePath = new URL("source-rootfs-shell-demo.json", shellDir).pathname;
const overlayPath = new URL("source-rootfs-shell-demo-profiles.json", shellDir).pathname;

/**
 * The shell's demo document as the shell build composes it
 * (`xtask vfs-image prepare-shell-demo`), for `packages` when given.
 */
function composedShellConfig(packages?: string[]): KandeloDemoConfig {
  const dir = mkdtempSync(join(tmpdir(), "kandelo-shell-demo-"));
  try {
    const out = join(dir, "demo.json");
    const args = ["vfs-image", "prepare-shell-demo", basePath, overlayPath, out];
    if (packages !== undefined) {
      writeFileSync(join(dir, "selection.json"), JSON.stringify({ schema: 1, packages }));
      args.push("--selection", join(dir, "selection.json"));
    }
    execFileSync(process.env.WASM_POSIX_XTASK_BIN!, args, { stdio: "pipe" });
    const config = parseKandeloDemoConfig(readFileSync(out, "utf8"));
    if (config === null) throw new Error("unparseable composed demo config");
    return config;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const trackedShellConfig = () => composedShellConfig();

/** The packages `profile` requires that `packages` lacks. */
function missing(profile: string, packages: string[]): string[] {
  return resolveDemoRequires(trackedShellConfig(), profile).filter(name => !packages.includes(name));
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

  it("keeps every profile without a selection", () => {
    const config = trackedShellConfig();
    const tracked = [basePath, overlayPath].flatMap(path =>
      Object.keys(JSON.parse(readFileSync(path, "utf8")).profiles ?? {}));
    expect(Object.keys(config.profiles ?? {}).sort()).toEqual([...new Set(tracked)].sort());
  });

  it("keeps only the base shell profile for the base selection", () => {
    const config = composedShellConfig(BASE);
    expect(Object.keys(config.profiles ?? {})).toEqual(["shell"]);
    expect(config.defaultProfile).toBe("shell");
    expect(missing("doom", BASE)).toEqual(["fbdoom"]);
  });

  it("keeps a profile once its packages are selected", () => {
    const config = composedShellConfig([...BASE, "fbdoom"]);
    expect(Object.keys(config.profiles ?? {}).sort()).toEqual(["doom", "shell"]);
  });

  it("names the runtime helpers a named package's activity still needs", () => {
    const selected = [...BASE, "scummvm"];
    expect(Object.keys(composedShellConfig(selected).profiles ?? {})).not.toContain("scummvm");
    expect(missing("scummvm", selected)).toEqual(["curl", "unzip", "python-browser-bundle"]);
  });

  it("keeps DOS games only with its launcher and import tools", () => {
    const engineOnly = [...BASE, "dosbox-pure"];
    expect(Object.keys(composedShellConfig(engineOnly).profiles ?? {})).not.toContain("dos-games");
    expect(missing("dos-games", engineOnly)).toEqual(["curl", "unzip", "python-browser-bundle"]);
    const complete = composedShellConfig([...BASE, "dosbox-pure", "curl", "unzip", "python-browser-bundle"]);
    expect(Object.keys(complete.profiles ?? {}).sort()).toEqual(["dos-games", "shell"]);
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
