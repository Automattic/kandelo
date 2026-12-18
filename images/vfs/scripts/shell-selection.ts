/**
 * Which of the shell's packages an image carries.
 *
 * The canonical shell carries every package its dependency contract
 * (images/vfs/manifests/shell) declares.
 * A PARTIAL shell — built by `./run.sh partial` so a developer can iterate on
 * a few packages without building the whole shell — carries the rootfs base
 * plus the packages they named. `xtask vfs-image build-shell` composes it and
 * filters its activities to the ones whose packages are present; this module
 * answers the shell audit's questions about the selection.
 *
 * WHY an explicit canonical variant rather than "a partial selection that
 * happens to list everything": the canonical composer's completeness checks
 * must stay exactly as strict as before. Canonical mode is never inferred
 * from a list that might be missing something.
 */
import { fileURLToPath } from "node:url";
import {
  readLockedPackageManifestDependencies,
  readShellDependencies,
} from "../../../packages/registry/shell/source-rootfs-shell-dependency-contract.mjs";
import {
  resolveDemoRequires,
  type KandeloDemoConfig,
} from "../../../web-libs/kandelo-session/src/demo-config";

export type ShellSelection =
  | { kind: "canonical" }
  | { kind: "partial"; packages: ReadonlySet<string> };

export const CANONICAL_SHELL_SELECTION: ShellSelection = Object.freeze({
  kind: "canonical",
});

export function partialShellSelection(packages: Iterable<string>): ShellSelection {
  return { kind: "partial", packages: new Set(packages) };
}

/** Whether `pkg`'s files belong in an image composed for `selection`. */
export function selectionIncludes(selection: ShellSelection, pkg: string): boolean {
  return selection.kind === "canonical" ? canonicalPackageNames.has(pkg) : selection.packages.has(pkg);
}

/** Every direct package in the validated shell recipe. */
export function readShellContractPackageNames(): ReadonlySet<string> {
  return new Set(readShellDependencies().map(({ name }: { name: string }) => name));
}

/**
 * Every profile's `requires` must name packages the shell actually declares,
 * so a typo or a renamed package cannot quietly drop an activity from every
 * partial image (or keep one whose package no longer exists).
 */
export function requireProfileRequirementsDeclared(
  config: KandeloDemoConfig,
  shellPackages: ReadonlySet<string>,
): void {
  for (const profileId of Object.keys(config.profiles ?? {})) {
    for (const pkg of resolveDemoRequires(config, profileId)) {
      if (!shellPackages.has(pkg)) {
        throw new Error(
          `demo profile ${profileId} requires ${pkg}, which is not a shell package ` +
            "(images/vfs/manifests/shell)",
        );
      }
    }
  }
}

// Base files retain rootfs ownership; optional shell files must be declared in
// the shell contract. Retired packages are not admitted by either contract.
const canonicalPackageNames = new Set([
  ...readShellContractPackageNames(),
  ...readLockedPackageManifestDependencies(fileURLToPath(
    new URL("../../../packages/registry/rootfs/package.toml", import.meta.url),
  )).map(({ name }: { name: string }) => name),
]);
