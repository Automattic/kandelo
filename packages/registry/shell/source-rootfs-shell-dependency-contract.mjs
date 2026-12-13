#!/usr/bin/env node

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { loadManifestFiles } from "../../../tools/mkrootfs/src/manifest-files.ts";
import { readShellContents } from "../../../images/vfs/lib/init/shell-manifest-files.ts";
import { validateManifestEntries } from "../../../tools/mkrootfs/src/validate.ts";
import { parseKandeloDemoConfig } from "../../../web-libs/kandelo-session/src/demo-config.ts";

const packageNamePattern = /^[a-z0-9][a-z0-9._-]*$/;
const packageVersionPattern = /^[A-Za-z0-9][A-Za-z0-9._+-]*$/;

export function readLockedPackageManifestDependencies(path) {
  const source = readFileSync(path, "utf8");
  const firstTable = source.search(/^[ \t]*\[/m);
  const topLevel = firstTable === -1 ? source : source.slice(0, firstTable);
  if (
    Array.from(topLevel.matchAll(/^[ \t]*depends_on[ \t]*=/gm)).length !== 1
  ) {
    throw new Error(
      `source-rootfs shell package manifest must declare depends_on exactly once: ${path}`,
    );
  }
  const match =
    /^[ \t]*depends_on[ \t]*=[ \t]*\[([\s\S]*?)\][ \t]*(?:#[^\r\n]*)?$/m.exec(
      topLevel,
    );
  if (match === null) {
    throw new Error(
      `source-rootfs shell package manifest has an unsupported depends_on array: ${path}`,
    );
  }
  let entries;
  try {
    const arrayBody = match[1]
      .replace(/#[^\r\n]*/g, "")
      .trim()
      .replace(/,$/, "");
    entries = JSON.parse(`[${arrayBody}]`);
  } catch (error) {
    throw new Error(
      `source-rootfs shell package manifest has an invalid depends_on array: ${path}`,
      { cause: error },
    );
  }
  if (!Array.isArray(entries) || entries.length === 0) {
    throw new Error(
      `source-rootfs shell package manifest must declare dependencies: ${path}`,
    );
  }
  const dependencies = entries.map((entry, index) => {
    if (typeof entry !== "string") {
      throw new Error(
        `source-rootfs shell package dependency ${index} must be a locked string: ${path}`,
      );
    }
    const at = entry.lastIndexOf("@");
    const name = entry.slice(0, at);
    const version = entry.slice(at + 1);
    if (
      at <= 0 ||
      at === entry.length - 1 ||
      !packageNamePattern.test(name) ||
      !packageVersionPattern.test(version)
    ) {
      throw new Error(
        `source-rootfs shell package dependency must be name@version, got ${JSON.stringify(entry)}: ${path}`,
      );
    }
    return { name, version };
  });
  const names = dependencies.map(({ name }) => name);
  if (new Set(names).size !== names.length) {
    throw new Error(
      `source-rootfs shell package dependency names must be unique: ${path}`,
    );
  }
  return dependencies;
}

export const shellPackageManifest = fileURLToPath(new URL("./package.toml", import.meta.url));
const rootfsContents = fileURLToPath(new URL("../../../images/rootfs/packages.kandelo-manifest", import.meta.url));
const shellDemoFiles = ["source-rootfs-shell-demo.json", "source-rootfs-shell-demo-profiles.json"];

/** Check that the image contents and its runnable profiles use locked packages. */
export function readShellDependencies(path = shellPackageManifest) {
  const entries = readShellContents();
  validateManifestEntries(entries);
  const baseNodes = new Map(loadManifestFiles([rootfsContents]).flatMap(entry =>
    entry.kind === "node" ? [[entry.path, entry]] : []));
  const required = new Set(["rootfs"]);
  const inherited = new Set();
  // A profile can need a producer's runtime variants even when a separate
  // transport package owns the installed command.
  for (const filename of shellDemoFiles) {
    const profileUrl = new URL(filename, import.meta.url);
    const config = parseKandeloDemoConfig(readFileSync(profileUrl, "utf8"));
    if (config === null) throw new Error(`unsupported shell demo config: ${filename}`);
    for (const profile of Object.values(config.profiles)) {
      for (const name of profile.requires ?? []) required.add(name);
    }
  }
  for (const entry of entries) {
    if (entry.kind === "node") for (const name of entry.requires ?? []) required.add(name);
    if (!entry.package || entry.package === "shell") continue;
    const base = entry.kind === "node" ? baseNodes.get(entry.path) : undefined;
    if (base?.package === entry.package && entry.kind === "node" &&
        ((entry.type === "f" && entry.lazyUrl && base.lazyUrl) ||
         (entry.type === "l" && entry.target === base.target))) {
      inherited.add(entry.package);
    } else {
      required.add(entry.package);
    }
  }

  const deps = readLockedPackageManifestDependencies(path);
  const actual = new Set(deps.map(({ name }) => name));
  const missing = [...required].filter(name => !actual.has(name));
  const extra = [...actual].filter(name => !required.has(name) && !inherited.has(name));
  if (missing.length || extra.length) {
    const details = [
      ...(missing.length ? [`missing: ${missing.join(", ")}`] : []),
      ...(extra.length ? [`extra: ${extra.join(", ")}`] : []),
    ];
    throw new Error(`shell package dependencies differ from the image MANIFEST (${details.join("; ")}): ${path}`);
  }
  return deps;
}

export function readShellResolverDependencies(path = shellPackageManifest) {
  // The caller imports rootfs and replaces Bash in place through separately
  // verified inputs. All other packages are exposed through the artifact resolver.
  return readShellDependencies(path).filter(({ name }) => name !== "rootfs" && name !== "bash");
}

if (
  process.argv[1] !== undefined &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href
) {
  if (process.argv.length !== 3 || process.argv[2] !== "--print-resolver-owned") {
    throw new Error("usage: source-rootfs-shell-dependency-contract.mjs --print-resolver-owned");
  }
  for (const { name } of readShellResolverDependencies()) console.log(name);
}
