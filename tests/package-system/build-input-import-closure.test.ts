import { existsSync, lstatSync, readFileSync, readdirSync } from "node:fs";
import {
  dirname,
  extname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { loadManifestFile } from "../../tools/mkrootfs/src/manifest-files";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const packages = discoverVfsImagePackages();
const CARGO_INPUT_PREFIX = "cargo:";
const sourceExtensions = new Set([
  ".cjs",
  ".cts",
  ".js",
  ".jsx",
  ".mjs",
  ".mts",
  ".ts",
  ".tsx",
]);

describe("package build input import closure", () => {
  it("maps source changes to every derived-image cache domain that uses them", () => {
    for (const changedPath of [
      "host/src/process.ts",
      "host/src/kernel-worker.ts",
    ]) {
      // Build guests and the legacy family builders track the host runtime.
      // The Rust assemblers that only run a layout audit track its VFS reader.
      expect(packagesAffectedBy(changedPath)).toEqual([
        "lamp",
        "nginx-php-vfs",
        "nginx-python-vfs",
        "web-stack-vfs",
        "wordpress",
        "wordpress-family-vfs",
      ]);
    }

    // Every image builder stamps `kernelAbi` into the image it writes, so the
    // generated ABI constants are in every derived image's cache identity.
    expect(packagesAffectedBy("host/src/generated/abi.ts")).toEqual(packages);
    // So is the image writer every builder drives.
    expect(
      packagesAffectedBy("images/vfs/lib/kandelo-image-fs.ts"),
    ).toEqual(packages);

    expect(
      packagesAffectedBy(
        "images/vfs/scripts/build-source-rootfs-shell-image.ts",
      ),
    ).toContain("shell");
    expect(packagesAffectedBy("host/src/vfs/tar.ts")).toContain("shell");
  });

  it("keeps local WordPress setup aliases outside product VFS builds", () => {
    for (const [packageName, buildScript] of [
      ["lamp", "packages/registry/lamp/build-lamp.sh"],
      ["wordpress", "packages/registry/wordpress/build-wordpress.sh"],
    ] as const) {
      const executableLines = readFileSync(join(repoRoot, buildScript), "utf8")
        .split(/\r?\n/)
        .filter(
          (line) => line.trim() !== "" && !line.trimStart().startsWith("#"),
        );
      expect(executableLines.join("\n")).not.toContain("setup.sh");
      expect(
        readFileSync(
          join(repoRoot, "packages", "registry", packageName, "build.toml"),
          "utf8",
        ),
      ).not.toContain("packages/registry/wordpress/setup.sh");
    }

    const lamp = readFileSync(join(repoRoot, "images/vfs/scripts/build-lamp-vfs-image.sh"), "utf8");
    expect(lamp).toContain('"$WASM_POSIX_DEP_MARIADB_DIR/share/mysql"');
    expect(lamp).toContain('--artifact "wordpress-source=');
    const lampManifest = readFileSync(join(repoRoot, "images/vfs/manifests/products/lamp.kandelo-manifest"), "utf8");
    expect(lampManifest).toContain("# @include wordpress-source.kandelo-manifest#core");

    const manifest = join(repoRoot, "images/vfs/manifests/products/wordpress-source.kandelo-manifest");
    expect(loadManifestFile(manifest, "core")).toContainEqual(expect.objectContaining({
      artifact: "wordpress-source",
      treeExclude: expect.arrayContaining(["wp-content/plugins/sqlite-database-integration"]),
    }));
    expect(loadManifestFile(manifest, "sqlite")).toContainEqual(expect.objectContaining({
      artifact: "sqlite-source",
      package: "wordpress-sqlite-integration-source",
    }));
    const sqliteBuilder = readFileSync(join(repoRoot, "images/vfs/scripts/build-wp-vfs-image.sh"), "utf8");
    expect(sqliteBuilder).toContain('--artifact "sqlite-source=');

    const localBuildScript = readFileSync(
      join(repoRoot, "packages/registry/wordpress/demo/build.sh"),
      "utf8",
    );
    expect(localBuildScript).toContain('bash "$SCRIPT_DIR/../setup.sh"');

    const localRunScript = readFileSync(
      join(repoRoot, "packages/registry/wordpress/demo/run.sh"),
      "utf8",
    );
    // WHY: the Node and browser demos now consume the same image-owned dinit
    // service topology. Running the demo must resolve or build that VFS image,
    // not silently reconstruct the former loose local WordPress tree.
    expect(localRunScript).not.toContain("../setup.sh");
    expect(localRunScript).toContain(
      'scripts/resolve-binary.sh" programs/wordpress.kandelo-disk',
    );
    expect(localRunScript).toContain('bash "$REPO_ROOT/run.sh" build wp-vfs');
  });

  for (const packageName of packages) {
    it(`${packageName} declares every repository-local relative import`, () => {
      const buildTomlPath = join(
        repoRoot,
        "packages",
        "registry",
        packageName,
        "build.toml",
      );
      const buildToml = readFileSync(buildTomlPath, "utf8");
      const declaredInputs = parseBuildInputs(buildToml);
      // `cargo:<crate>` entries name a workspace crate whose closure xtask
      // expands at keying time; they are not repository paths to follow.
      const pathInputs = declaredInputs.filter(
        (input) => !input.startsWith(CARGO_INPUT_PREFIX),
      );
      const declaredPaths = pathInputs.map((input) =>
        resolve(repoRoot, input),
      );
      const scriptPath = buildToml.match(
        /^script_path\s*=\s*"([^"]+)"\s*$/m,
      )?.[1];

      expect(declaredInputs.length).toBeGreaterThan(0);
      expect(declaredInputs).toEqual([...new Set(declaredInputs)]);
      expect(scriptPath, `${packageName} has no build script`).toBeDefined();
      expect(declaredInputs).toContain(scriptPath);
      for (const declaredPath of declaredPaths) {
        expect(
          existsSync(declaredPath),
          `${packageName} declares missing input ${relative(repoRoot, declaredPath)}`,
        ).toBe(true);
      }

      // Directories are recursive cache coverage boundaries. They are not all
      // execution roots: follow imports into them from the declared build
      // scripts instead of treating unrelated siblings as build dependencies.
      const sourceQueue = declaredPaths.filter(
        (inputPath) =>
          !lstatSync(inputPath).isDirectory() &&
          sourceExtensions.has(extname(inputPath)),
      );
      const inspected = new Set<string>();
      const missing = new Set<string>();

      while (sourceQueue.length > 0) {
        const sourcePath = sourceQueue.pop()!;
        if (inspected.has(sourcePath)) continue;
        inspected.add(sourcePath);

        for (const specifier of relativeImportSpecifiers(
          readFileSync(sourcePath, "utf8"),
        )) {
          const importedPath = resolveImport(sourcePath, specifier);
          expect(
            importedPath,
            `${relative(repoRoot, sourcePath)} has unresolved import ${specifier}`,
          ).not.toBeNull();
          if (importedPath === null) continue;

          expect(
            isWithin(repoRoot, importedPath),
            `${relative(repoRoot, sourcePath)} imports outside the repository: ${specifier}`,
          ).toBe(true);

          if (
            !declaredPaths.some((declaredPath) =>
              covers(declaredPath, importedPath),
            )
          ) {
            missing.add(
              `${relative(repoRoot, importedPath)} (imported by ${relative(repoRoot, sourcePath)})`,
            );
          }
          if (sourceExtensions.has(extname(importedPath)))
            sourceQueue.push(importedPath);
        }
      }

      expect(
        [...missing].sort(),
        `${packageName} omits repository-local inputs:\n${[...missing].sort().join("\n")}`,
      ).toEqual([]);
    });
  }

  it("makes every MariaDB VFS input deterministic", () => {
    for (const [packageName, builderPath, minimumRevision] of [
      ["mariadb-test", "images/vfs/scripts/build-mariadb-test-vfs-image.ts", 4],
      ["mariadb-vfs", "images/vfs/scripts/build-mariadb-vfs-image.sh", 5],
    ] as const) {
      const manifest = readFileSync(
        join(repoRoot, "packages", "registry", packageName, "package.toml"),
        "utf8",
      );
      const buildToml = readFileSync(
        join(repoRoot, "packages", "registry", packageName, "build.toml"),
        "utf8",
      );
      const builder = readFileSync(join(repoRoot, builderPath), "utf8");
      const revision = Number(
        buildToml.match(/^revision\s*=\s*(\d+)\s*$/m)?.[1],
      );

      expect(manifest).toMatch(
        /^depends_on\s*=\s*\[[\s\S]*?"coreutils@9\.6"[\s\S]*?\]/m,
      );
      expect(revision).toBeGreaterThanOrEqual(minimumRevision);
      const image = packageName === "mariadb-vfs" ? "mariadb" : packageName;
      const entries = loadManifestFile(
        join(repoRoot, "images/vfs/manifests/products", `${image}.kandelo-manifest`), "commands",
      );
      expect(entries).toContainEqual(expect.objectContaining({
        kind: "node", type: "f", path: "/bin/coreutils", mode: 0o755,
        package: "coreutils", artifact: "coreutils",
      }));
      if (packageName === "mariadb-vfs") {
        expect(buildToml).toContain('"cargo:xtask"');
        expect(builder).toContain('build-deps resolve "$package" --arch "$dep_arch"');
        expect(builder).toContain('WASM_POSIX_DEP_COREUTILS_DIR/coreutils.wasm');
        expect(builder).toContain('coreutils-aliases.kandelo-manifest#aliases');
        continue;
      }
      expect(builder).toContain("coreutils: Uint8Array;");
      expect(builder).toContain(`installProductManifest(fs, "${image}#commands", { dash: inputs.dash, coreutils: inputs.coreutils })`);
      expect(builder).toContain(
        "const coreutilsRoot = process.env.WASM_POSIX_DEP_COREUTILS_DIR;",
      );
      expect(builder).toMatch(
        /coreutils:\s*new Uint8Array\(\s*readFileSync\(coreutilsRoot\s*\?\s*join\(coreutilsRoot, "coreutils\.wasm"\)\s*:\s*resolveBinary\("programs\/coreutils\/coreutils\.wasm"\)\)/,
      );
      expect(builder).not.toContain(
        'tryResolveBinary("programs/coreutils/coreutils.wasm")',
      );
    }
  });
});

function packagesAffectedBy(changedPath: string): string[] {
  const absoluteChangedPath = resolve(repoRoot, changedPath);
  return packages
    .filter((packageName) => {
      const buildTomlPath = join(
        repoRoot,
        "packages",
        "registry",
        packageName,
        "build.toml",
      );
      const declaredPaths = parseBuildInputs(
        readFileSync(buildTomlPath, "utf8"),
      )
        .filter((input) => !input.startsWith(CARGO_INPUT_PREFIX))
        .map((input) => resolve(repoRoot, input));
      return declaredPaths.some((declaredPath) =>
        covers(declaredPath, absoluteChangedPath),
      );
    })
    .sort();
}

function discoverVfsImagePackages(): string[] {
  const registryRoot = join(repoRoot, "packages", "registry");
  return readdirSync(registryRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .filter((packageName) => {
      const manifestPath = join(registryRoot, packageName, "package.toml");
      if (!existsSync(manifestPath)) return false;
      const manifest = readFileSync(manifestPath, "utf8");
      return manifest
        .split(/^\s*\[\[outputs\]\]\s*$/m)
        .slice(1)
        .some((block) =>
          /^\s*wasm\s*=\s*"[^"]+\.kandelo-disk"\s*(?:#.*)?$/m.test(block),
        );
    })
    .sort();
}

function parseBuildInputs(buildToml: string): string[] {
  const lines = buildToml.split(/\r?\n/);
  const start = lines.findIndex((line) => /^inputs\s*=\s*\[\s*$/.test(line));
  if (start < 0) throw new Error("build.toml has no multiline inputs array");

  const inputs: string[] = [];
  for (const line of lines.slice(start + 1)) {
    if (/^\s*\]\s*$/.test(line)) return inputs;
    const match = line.match(/^\s*"([^"]+)"\s*,?\s*(?:#.*)?$/);
    if (match) inputs.push(match[1]);
  }
  throw new Error("build.toml inputs array is not terminated");
}

function relativeImportSpecifiers(source: string): string[] {
  const specifiers = new Set<string>();
  // The image builders run through tsx, which strips type-only imports. Those
  // declarations cannot change the generated image bytes and are therefore
  // outside the executable import closure. Mixed imports remain runtime
  // inputs. A package may still declare a schema-only module explicitly when
  // that authored contract belongs in its provenance, as shell does for the
  // deferred-layer descriptor.
  const runtimeSource = source.replace(
    /\b(?:import|export)\s+type\b[^;]*?\bfrom\s*["'][^"']+["']\s*;?/gs,
    "",
  );
  const patterns = [
    /\b(?:import|export)\s+(?:[^"'();]*?\s+from\s*)?["'](\.[^"']*)["']/gs,
    /\bimport\s*\(\s*["'](\.[^"']*)["']\s*\)/g,
    /\brequire(?:\.resolve)?\s*\(\s*["'](\.[^"']*)["']\s*\)/g,
  ];
  for (const pattern of patterns) {
    for (const match of runtimeSource.matchAll(pattern))
      specifiers.add(match[1]);
  }
  return [...specifiers];
}

function resolveImport(
  sourcePath: string,
  rawSpecifier: string,
): string | null {
  const specifier = rawSpecifier.replace(/[?#].*$/, "");
  const unresolved = resolve(dirname(sourcePath), specifier);
  const extension = extname(unresolved);
  const candidates = [unresolved];

  if (extension === ".js") {
    candidates.push(
      unresolved.slice(0, -3) + ".ts",
      unresolved.slice(0, -3) + ".tsx",
    );
  } else if (extension === ".mjs") {
    candidates.push(unresolved.slice(0, -4) + ".mts");
  } else if (extension === ".cjs") {
    candidates.push(unresolved.slice(0, -4) + ".cts");
  } else if (extension === "") {
    for (const sourceExtension of sourceExtensions) {
      candidates.push(unresolved + sourceExtension);
      candidates.push(join(unresolved, `index${sourceExtension}`));
    }
    candidates.push(unresolved + ".json");
  }

  return (
    candidates.find(
      (candidate) =>
        existsSync(candidate) && !lstatSync(candidate).isDirectory(),
    ) ?? null
  );
}

function covers(declaredPath: string, importedPath: string): boolean {
  if (declaredPath === importedPath) return true;
  return (
    lstatSync(declaredPath).isDirectory() &&
    isWithin(declaredPath, importedPath)
  );
}

function isWithin(parent: string, child: string): boolean {
  const childRelative = relative(parent, child);
  return (
    childRelative === "" ||
    (!isAbsolute(childRelative) &&
      childRelative !== ".." &&
      !childRelative.startsWith(`..${sep}`))
  );
}
