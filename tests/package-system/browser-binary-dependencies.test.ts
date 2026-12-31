import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  browserBinariesImports,
  browserRequiredBinariesImports,
  browserRequiredInputs,
} from "../../apps/browser-demos/browser-binary-imports.mjs";
import { browserAssetImportsForPolicy } from "../../scripts/ci-check-browser-assets";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const registryRoot = join(repoRoot, "packages", "registry");
function registryPackageDirs(): string[] {
  return readdirSync(registryRoot)
    .map((name) => join(registryRoot, name))
    .filter((path) => statSync(path).isDirectory())
    .filter((path) => existsSync(join(path, "package.toml")));
}

function firstTomlString(text: string, key: string): string | undefined {
  return text.match(new RegExp(`^\\s*${key}\\s*=\\s*"([^"]+)"`, "m"))?.[1];
}

describe("browser binary dependencies", () => {
  it("declares the non-forking policy selected by sealed build scripts", () => {
    const projection = JSON.parse(
      readFileSync(join(registryRoot, "program-packages.json"), "utf8"),
    ) as {
      packages: Record<string, {
        members: Array<{ kind: string; forkInstrumentation?: string }>;
      }>;
    };
    let inspected = 0;
    for (const packageDir of registryPackageDirs()) {
      const buildPath = join(packageDir, "build.toml");
      if (!existsSync(buildPath)) continue;
      const scriptPath = firstTomlString(readFileSync(buildPath, "utf8"), "script_path");
      if (!scriptPath) continue;
      const script = readFileSync(join(repoRoot, scriptPath), "utf8");
      if (!/^\s*export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled\s*$/m.test(script)) continue;
      const packageName = firstTomlString(
        readFileSync(join(packageDir, "package.toml"), "utf8"), "name",
      )!;
      const outputs = projection.packages[packageName]?.members
        .filter((member) => member.kind === "output");
      expect(outputs?.length, packageName).toBeGreaterThan(0);
      for (const output of outputs!) {
        expect(output.forkInstrumentation, packageName).toBe("disabled");
      }
      inspected += 1;
    }
    expect(inspected).toBeGreaterThan(0);
  });

  it("requires a build.toml sidecar for every registry package with a build", () => {
    const missingBuildToml = registryPackageDirs()
      .filter((packageDir) => {
        const manifest = readFileSync(join(packageDir, "package.toml"), "utf8");
        if (firstTomlString(manifest, "kind") === "source" && !/^\s*\[build\]/m.test(manifest)) {
          return false;
        }
        return !existsSync(join(packageDir, "build.toml"));
      })
      .map((packageDir) => relative(repoRoot, packageDir));

    expect(missingBuildToml).toEqual([]);
  });

  it("gives every locally mirrored composite VFS image a declared package owner", () => {
    // The build scripts of the packages whose outputs are complete VFS images
    // mirrored without fork instrumentation. Archive helpers such as
    // build-nethack-zip.sh mirror a declared member of an existing package
    // instead, so their variable-based calls belong to that package's ordinary
    // multi-file generation contract rather than this ownership audit.
    const imageBuildScripts = registryPackageDirs()
      .filter((packageDir) =>
        /^\s*wasm\s*=\s*"[^"]+\.kandelo-disk"\s*$/m.test(
          readFileSync(join(packageDir, "package.toml"), "utf8"),
        ) && existsSync(join(packageDir, "build.toml")))
      .map((packageDir) =>
        firstTomlString(readFileSync(join(packageDir, "build.toml"), "utf8"), "script_path"))
      .filter((scriptPath): scriptPath is string => scriptPath !== undefined && scriptPath !== null)
      .filter((scriptPath) =>
        /^\s*export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled\s*$/m.test(
          readFileSync(join(repoRoot, scriptPath), "utf8"),
        ));
    const installers = [...new Set(imageBuildScripts)]
      .flatMap((relativeScript) => {
        const scriptPath = join(repoRoot, relativeScript);
        const lines = readFileSync(scriptPath, "utf8").split("\n");
        return lines
          .filter((line) => /^\s*install_local_binary\s+/.test(line))
          .map((line) => {
            const match = line.match(
              /^\s*install_local_binary\s+([a-z0-9][a-z0-9+._-]*)\s+"([^"']+)"\s*$/,
            );
            const artifactName = (path: string | undefined) =>
              path?.match(/\/([a-z0-9][a-z0-9+._-]*\.kandelo-disk)$/)?.[1];
            let sourceArtifact = artifactName(match?.[2]);
            const variable = match?.[2].match(/^\$([a-zA-Z_][a-zA-Z0-9_]*)$/)?.[1];
            if (variable) {
              // Recipes share the staged path across image assembly,
              // validation, and publication. Every literal assignment of it
              // (one per build mode) must name the same artifact.
              const assigned = new Set(lines
                .map((candidate) => candidate.trim())
                .filter((candidate) => candidate.startsWith(`${variable}=`))
                .map((candidate) =>
                  artifactName(candidate.slice(variable.length + 1).match(/^"([^"']+)"$/)?.[1])));
              sourceArtifact = assigned.size === 1 ? [...assigned][0] : undefined;
            }
            if (!match || !sourceArtifact) {
              throw new Error(
                `composite VFS installer must name its package and have a literal source artifact basename: ${scriptPath}: ${line.trim()}`,
              );
            }
            return {
              packageName: match[1]!,
              sourceArtifact,
              scriptPath,
            };
          });
      });
    expect(installers.length).toBeGreaterThan(0);

    const projection = JSON.parse(
      readFileSync(join(registryRoot, "program-packages.json"), "utf8"),
    ) as {
      packages: Record<string, {
        members: Array<{
          kind: string;
          sourceArtifact: string;
          mirrorPath: string;
          forkInstrumentation?: string;
        }>;
      }>;
    };

    for (const { packageName, sourceArtifact } of installers) {
      expect(existsSync(join(registryRoot, packageName, "package.toml"))).toBe(true);
      expect(existsSync(join(registryRoot, packageName, "build.toml"))).toBe(true);
      expect(projection.packages[packageName]?.members).toEqual([
        expect.objectContaining({
          kind: "output",
          sourceArtifact,
          mirrorPath: `${packageName}.kandelo-disk`,
          forkInstrumentation: "disabled",
        }),
      ]);
    }
  });

  it("keeps SourceOnly browser checks graph-scoped while the default checker includes optional gallery paths", () => {
    const optionalGalleryPaths = [
      "programs/wasm32/fbtest.wasm",
      "programs/wasm32/mariadb-vfs.kandelo-disk",
      "programs/wasm64/mariadb-vfs.kandelo-disk",
    ];
    const sourceOnlySpecs = browserAssetImportsForPolicy(
      repoRoot,
      "source-only-v1",
    );
    const defaultSpecs = browserAssetImportsForPolicy(repoRoot, undefined);

    expect(sourceOnlySpecs).toEqual(
      expect.arrayContaining(["@kernel-wasm", "@rootfs-vfs"]),
    );
    // The images' lazy programs are not browser imports: a deployment serves
    // whatever the built images reference, from their own lazy entries.
    expect(sourceOnlySpecs).not.toContain(
      "@binaries/programs/wasm32/bash/bash.wasm",
    );
    expect(sourceOnlySpecs).not.toEqual(
      expect.arrayContaining(
        optionalGalleryPaths.map((path) => `@binaries/${path}`),
      ),
    );
    expect(defaultSpecs).toEqual(
      expect.arrayContaining(
        optionalGalleryPaths.map((path) => `@binaries/${path}`),
      ),
    );
  });

  it("keeps dinit's canonical multi-output projection path in the index", () => {
    // The browser app no longer imports dinit.wasm directly: since
    // "Browser: Let VFS images describe the machines they contain" (#1409),
    // dinit ships inside each VFS image and boots as the image's first user
    // process. The projection index remains the canonical multi-output
    // contract for every consumer that does resolve the binary.
    const index = JSON.parse(
      readFileSync(join(registryRoot, "program-packages.json"), "utf8"),
    );
    const members = index.packages.dinit.members as Array<{
      sourceArtifact: string;
      mirrorPath: string;
      outputName: string;
    }>;
    expect(members).toHaveLength(3);
    const dinit = members.find((member) => member.outputName === "dinit");
    expect(dinit).toEqual(
      expect.objectContaining({
        sourceArtifact: "dinit.wasm",
        mirrorPath: "dinit/dinit.wasm",
      }),
    );
  });

  it("never imports a multi-member package output at its flat spelling", () => {
    // `selectedFlatProgramPackage` in host/src/shared/binary-resolver.ts throws for
    // the legacy flat spelling of an output owned by a multi-member package.
    // An import written that way therefore fails at resolve time rather than
    // at build time, so check every `@binaries` import against the index.
    const index = JSON.parse(
      readFileSync(join(registryRoot, "program-packages.json"), "utf8"),
    );
    const packages = index.packages as Record<string, {
      members: Array<{ kind: string; mirrorPath: string }>;
    }>;
    const flatOnlyOwners = new Map<string, string>();
    for (const [packageName, projection] of Object.entries(packages)) {
      if (projection.members.length <= 1) continue;
      for (const member of projection.members) {
        if (member.kind !== "output") continue;
        const flat = member.mirrorPath.split("/").at(-1)!;
        flatOnlyOwners.set(flat, packageName);
      }
    }
    // A true single-member package keeps the flat spelling valid even when a
    // multi-member package also produces that output name.
    for (const [packageName, projection] of Object.entries(packages)) {
      if (projection.members.length > 1) continue;
      for (const member of projection.members) {
        if (member.kind !== "output") continue;
        flatOnlyOwners.delete(member.mirrorPath.split("/").at(-1)!);
      }
    }

    const offenders = browserBinariesImports(repoRoot).flatMap((relPath) => {
      const components = relPath.split("/");
      if (components.length !== 3 || components[0] !== "programs") return [];
      const owner = flatOnlyOwners.get(components[2]!);
      return owner === undefined
        ? []
        : [`${relPath} belongs to multi-member package ${owner}`];
    });
    expect(offenders).toEqual([]);
  });

  it("discovers syntax-level imports without treating generated source strings as imports", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-imports-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "imports.ts"),
        [
          "const generated = `import ignored from \"@binaries/programs/ignored.wasm?url\";`;",
          "import actual from \"@binaries/programs/actual.wasm?url\";",
          "const dynamic = import(\"@binaries/programs/dynamic.wasm?url\");",
          "const optional = import.meta.glob(\"../../binaries/programs/optional.kandelo-disk\", { query: \"?url\", import: \"default\" });",
          "const unrelated = import.meta.glob(\"./ordinary-module.ts\");",
          "void generated; void actual; void dynamic; void optional; void unrelated;",
        ].join("\n"),
      );
      expect(browserBinariesImports(fixtureRoot)).toEqual([
        "programs/wasm32/actual.wasm",
        "programs/wasm32/dynamic.wasm",
        "programs/wasm32/optional.kandelo-disk",
      ]);
      expect(browserBinariesImports(fixtureRoot, { includeOptionalGlobs: false }))
        .toEqual([
          "programs/wasm32/actual.wasm",
          "programs/wasm32/dynamic.wasm",
        ]);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("keeps generated browser reports outside authored import authority", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-reports-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      const nestedSource = join(browserRoot, "pages", "test-results");
      mkdirSync(nestedSource, { recursive: true });
      writeFileSync(join(browserRoot, "entry.ts"),
        'import guest from "@binaries/programs/hello.wasm?url";');
      writeFileSync(join(nestedSource, "authored.ts"),
        'import guest from "@binaries/programs/nested.wasm?url";');
      for (const output of ["test-results", "playwright-report"]) {
        const resources = join(browserRoot, output, "resources");
        mkdirSync(resources, { recursive: true });
        // A real JSON response saved as JavaScript by Playwright's trace
        // recorder must not make an authored-source audit parse network data.
        writeFileSync(join(resources, "response.js"),
          '{\n\t"Comment-authors": "",\n\t"Engine-authors": "table"\n}');
        writeFileSync(join(resources, "captured-module.js"),
          'import ignored from "@binaries/programs/captured.wasm?url";');
      }
      expect(browserBinariesImports(fixtureRoot)).toEqual([
        "programs/wasm32/hello.wasm",
        "programs/wasm32/nested.wasm",
      ]);
      writeFileSync(join(nestedSource, "authored.ts"),
        '{\n\t"Comment-authors": ""\n}');
      expect(() => browserBinariesImports(fixtureRoot)).toThrow(
        /browser source failed to parse: .*authored\.ts:.*Missing semicolon/,
      );
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("rejects array-valued globs instead of admitting syntax Vite cannot mirror exactly", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-imports-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "imports.ts"),
        "const local = import.meta.glob([\"../../local-binaries/programs/local.kandelo-disk\"], { query: \"?url\", import: \"default\" });\n",
      );
      expect(() => browserBinariesImports(fixtureRoot)).toThrow(
        "array-valued import.meta.glob is not admitted",
      );
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("derives required binaries from the reachable product graph", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-required-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(join(browserRoot, "product"), { recursive: true });
      mkdirSync(join(fixtureRoot, "binaries", "programs"), {
        recursive: true,
      });
      writeFileSync(
        join(browserRoot, "entry.ts"),
        [
          'import "./product/required";',
          'void import("./product/dynamic.ts");',
        ].join("\n"),
      );
      writeFileSync(
        join(browserRoot, "product", "required.ts"),
        [
          'import direct from "@binaries/programs/direct.wasm?url";',
          'import nested from "./nested";',
          "void direct; void nested;",
        ].join("\n"),
      );
      writeFileSync(
        join(browserRoot, "product", "nested.ts"),
        [
          'import nested from "../../../binaries/programs/nested.wasm?url";',
          "export default nested;",
        ].join("\n"),
      );
      writeFileSync(
        join(browserRoot, "product", "dynamic.ts"),
        [
          'import dynamic from "@binaries/programs/wasm64/dynamic.wasm?url";',
          "void dynamic;",
        ].join("\n"),
      );
      writeFileSync(
        join(browserRoot, "unreachable.ts"),
        'import unused from "@binaries/programs/unreachable.wasm?url";\nvoid unused;\n',
      );

      expect(
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"]),
      ).toEqual([
        "programs/wasm32/direct.wasm",
        "programs/wasm32/nested.wasm",
        "programs/wasm64/dynamic.wasm",
      ]);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("follows the real repository alias and TypeScript .js substitution", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-alias-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      const hostRoot = join(fixtureRoot, "host", "src");
      mkdirSync(browserRoot, { recursive: true });
      mkdirSync(hostRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "package.json"),
        JSON.stringify({
          dependencies: {
            react: "1.0.0",
            "@scope/external": "1.0.0",
          },
        }),
      );
      writeFileSync(
        join(browserRoot, "entry.ts"),
        [
          'import React from "react";',
          'import external from "@scope/external/subpath";',
          'import feature from "@host/feature.js";',
          "void React; void external; void feature;",
        ].join("\n"),
      );
      writeFileSync(
        join(hostRoot, "feature.ts"),
        [
          'import feature from "@binaries/programs/feature.wasm?url";',
          "export default feature;",
        ].join("\n"),
      );

      expect(
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"]),
      ).toEqual(["programs/wasm32/feature.wasm"]);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("rejects unknown repository aliases and undeclared packages", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-unknown-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "package.json"),
        JSON.stringify({ dependencies: { react: "1.0.0" } }),
      );
      writeFileSync(
        join(browserRoot, "entry.ts"),
        'import value from "@unknown/internal";\nvoid value;\n',
      );
      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"])
      ).toThrow(/unknown package or repository alias @unknown\/internal/);

      writeFileSync(
        join(browserRoot, "entry.ts"),
        'import value from "undeclared-package";\nvoid value;\n',
      );
      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"])
      ).toThrow(/unknown package or repository alias undeclared-package/);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("derives JavaScript entries from the selected HTML files", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-html-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "entry-a.ts"),
        'import value from "@binaries/programs/a.wasm?url";\nvoid value;\n',
      );
      writeFileSync(
        join(browserRoot, "entry-b.ts"),
        'import value from "@binaries/programs/b.wasm?url";\nvoid value;\n',
      );
      const html = join(browserRoot, "index.html");
      writeFileSync(
        html,
        '<script type="module" src="./entry-a.ts"></script>\n',
      );
      expect(browserRequiredInputs(fixtureRoot, {
        htmlEntryFiles: ["index.html"],
      }).imports).toEqual(["programs/wasm32/a.wasm"]);

      // The HTML file, not a duplicated workflow path, owns the Vite entry.
      writeFileSync(
        html,
        '<script type="module" src="./entry-b.ts"></script>\n',
      );
      expect(browserRequiredInputs(fixtureRoot, {
        htmlEntryFiles: ["index.html"],
      }).imports).toEqual(["programs/wasm32/b.wasm"]);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("distinguishes virtual artifact capabilities from optional dev metadata", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-capability-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "entry.ts"),
        [
          'import kernel from "@kernel-wasm?url";',
          'import products from "virtual:kandelo-pages-vfs-products";',
          'import rootfs from "@rootfs-vfs?url";',
          'import partial from "virtual:kandelo-partial-image";',
          "void kernel; void products; void rootfs; void partial;",
        ].join("\n"),
      );

      expect(browserRequiredInputs(fixtureRoot, {
        entryFiles: ["entry.ts"],
      })).toEqual({
        imports: [],
        capabilities: ["kernel-wasm", "pages-vfs-products", "rootfs-vfs"],
      });
      writeFileSync(join(browserRoot, "entry.ts"),
        'import partial from "virtual:kandelo-partial-image-unknown";\n');
      expect(() => browserRequiredInputs(fixtureRoot, {
        entryFiles: ["entry.ts"],
      })).toThrow(/unknown package or repository alias/);
      writeFileSync(join(browserRoot, "entry.ts"),
        'const partial = import.meta.glob("virtual:kandelo-partial-image");\n');
      expect(() => browserRequiredInputs(fixtureRoot, {
        entryFiles: ["entry.ts"],
      })).toThrow(/virtual-module glob/);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("fails closed across entry, alias, HTML, and source symlink escapes", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-escape-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      const hostRoot = join(fixtureRoot, "host", "src");
      mkdirSync(browserRoot, { recursive: true });
      mkdirSync(hostRoot, { recursive: true });
      writeFileSync(join(fixtureRoot, "outside.ts"), "export default 1;\n");
      writeFileSync(
        join(browserRoot, "entry.ts"),
        'import value from "@host/../../outside.ts";\nvoid value;\n',
      );
      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"])
      ).toThrow(/alias import escapes @host/);
      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["../../../outside.ts"])
      ).toThrow(/entry escapes the app/);

      writeFileSync(
        join(browserRoot, "index.html"),
        '<script type="module" src="../../../outside.ts"></script>\n',
      );
      expect(() => browserRequiredInputs(fixtureRoot, {
        htmlEntryFiles: ["index.html"],
      })).toThrow(/HTML module escapes the app/);

      symlinkSync(join(fixtureRoot, "outside.ts"), join(browserRoot, "linked.ts"));
      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["linked.ts"])
      ).toThrow(/source module is a symlink/);

      writeFileSync(
        join(browserRoot, "entry.ts"),
        'import value from "./linked.ts";\nvoid value;\n',
      );
      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"])
      ).toThrow(/source module is a symlink/);

      symlinkSync(join(browserRoot, "index.html"), join(browserRoot, "linked.html"));
      expect(() => browserRequiredInputs(fixtureRoot, {
        htmlEntryFiles: ["linked.html"],
      })).toThrow(/HTML entry is not a regular file/);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("keeps reachable optional gallery globs out of required materialization", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-glob-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "entry.ts"),
        [
          'import required from "@binaries/programs/required.wasm?url";',
          'const optional = import.meta.glob("../../binaries/programs/optional.kandelo-disk", { query: "?url", import: "default" });',
          "void required; void optional;",
        ].join("\n"),
      );
      writeFileSync(
        join(browserRoot, "unreachable.ts"),
        'import unused from "@binaries/programs/unreachable.wasm?url";\nvoid unused;\n',
      );

      expect(
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"]),
      ).toEqual(["programs/wasm32/required.wasm"]);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("fails closed when a reachable source glob cannot be projected", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-source-glob-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        join(browserRoot, "entry.ts"),
        'const modules = import.meta.glob("./plugins/*.ts");\nvoid modules;\n',
      );

      expect(() =>
        browserRequiredBinariesImports(fixtureRoot, ["entry.ts"])
      ).toThrow(/unsupported source glob/);
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });

  it("does not derive commit-bound browser imports through source symlinks", () => {
    const fixtureRoot = mkdtempSync(join(tmpdir(), "kandelo-browser-symlink-"));
    try {
      const browserRoot = join(fixtureRoot, "apps", "browser-demos");
      const ambientSource = join(fixtureRoot, "ambient.ts");
      mkdirSync(browserRoot, { recursive: true });
      writeFileSync(
        ambientSource,
        'import binary from "@binaries/programs/wasm32/ambient.wasm?url";\nvoid binary;\n',
      );
      symlinkSync(ambientSource, join(browserRoot, "linked.ts"));

      expect(() => browserBinariesImports(fixtureRoot)).toThrow(
        /browser source tree contains a symlink/,
      );
    } finally {
      rmSync(fixtureRoot, { recursive: true, force: true });
    }
  });
});
