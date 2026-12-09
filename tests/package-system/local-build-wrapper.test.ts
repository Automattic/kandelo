import {
  chmodSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { afterEach, describe, expect, it } from "vitest";

const repoRoot = resolve(import.meta.dirname, "../..");
const roots: string[] = [];
const successfulResult = JSON.stringify({
  schema: 1,
  policy: "source-only-v1",
  outcome: "succeeded",
  nodes: [
    {
      node: { kind: "package", name: "base", target_arch: "wasm32" },
      state: "succeeded",
      disposition: "cached",
    },
    {
      node: { kind: "package", name: "app", target_arch: "wasm32" },
      state: "succeeded",
      disposition: "published",
    },
    {
      node: { kind: "product", id: "browser-app" },
      state: "succeeded",
      disposition: "cached",
    },
  ],
});
const failedResult = JSON.stringify({
  schema: 1,
  policy: "source-only-v1",
  outcome: "failed",
  nodes: [
    {
      node: { kind: "package", name: "base", target_arch: "wasm32" },
      state: "succeeded",
      disposition: "cached",
    },
    {
      node: { kind: "package", name: "app", target_arch: "wasm32" },
      state: "failed",
      exit_code: 1,
    },
    {
      node: { kind: "product", id: "browser-app" },
      state: "blocked",
      failed_ancestors: [
        { kind: "package", name: "app", target_arch: "wasm32" },
      ],
    },
  ],
});

afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true });
  }
});

function makeFixture(
  result = successfulResult,
  cargoStatus = 0,
  nixChatter = false,
) {
  const root = mkdtempSync(join(tmpdir(), "kandelo-local-build-wrapper-"));
  const bin = join(root, "bin");
  const home = join(root, "home");
  const cargoRecord = join(root, "cargo.args");
  const cargoPathRecord = join(root, "cargo.path");
  const ghRecord = join(root, "gh.calls");
  const nixRecord = join(root, "nix.calls");
  const npxRecord = join(root, "npx.calls");
  roots.push(root);
  mkdirSync(bin);
  mkdirSync(home);

  writeFileSync(
    join(bin, "rustc"),
    `#!/usr/bin/env bash
cat <<'EOF'
rustc 1.99.0
binary: rustc
commit-hash: fixture
commit-date: 2026-08-23
host: fixture-host-target
release: 1.99.0
LLVM version: 20.0.0
EOF
`,
  );
  writeFileSync(
    join(bin, "cargo"),
    `#!/usr/bin/env bash
printf '%s\\n' "$@" > "$CARGO_RECORD"
printf '%s\\n' "$PATH" > "$CARGO_PATH_RECORD"
# Prerequisites succeed; only the graph runner owns the failed graph result.
if [[ " $* " == *" bootstrap sdk "* || " $* " == *" bootstrap sysroot64 "* ]]; then exit 0; fi
printf '%s\\n' "$FAKE_LOCAL_BUILD_RESULT"
exit "$FAKE_CARGO_STATUS"
`,
  );
  writeFileSync(
    join(bin, "gh"),
    `#!/usr/bin/env bash
printf 'call\n' >> "$GH_RECORD"
exit 91
`,
  );
  writeFileSync(
    join(bin, "nix"),
    `#!/usr/bin/env bash
printf 'call\\n' >> "$NIX_RECORD"
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--command" ]; then
    shift
    if [ "$FAKE_NIX_CHATTER" = "1" ] && [ "$1" = "true" ]; then
      printf 'fixture nix preparation warning\n'
    fi
    if [ "$FAKE_NIX_CHATTER" = "1" ] && [ "\${KANDELO_DEV_SHELL_QUIET:-}" != "1" ]; then
      printf 'fixture dev-shell banner\n'
    fi
    export KANDELO_DEV_SHELL_TOOL_PATH="$FAKE_TOOL_PATH"
    exec "$@"
  fi
  shift
done
exit 90
`,
  );
  writeFileSync(
    join(bin, "npm"),
    `#!/usr/bin/env bash
exit 0
`,
  );
  writeFileSync(
    join(bin, "npx"),
    `#!/usr/bin/env bash
{
  printf 'policy=%s\n' "\${WASM_POSIX_RESOLUTION_POLICY:-<unset>}"
  printf 'root=%s\n' "\${WASM_POSIX_SOURCE_ONLY_BINARY_ROOT:-<unset>}"
  printf 'product-map=%s\n' "\${KANDELO_PAGES_PRODUCT_MAP:-<unset>}"
  printf 'asset-group=%s\n' "\${KANDELO_PAGES_VFS_ASSET_GROUP_DIR:-<unset>}"
  for arg in "$@"; do
    printf 'arg=%s\n' "$arg"
  done
  printf 'end\n'
} >> "$NPX_RECORD"
`,
  );
  for (const name of ["rustc", "cargo", "gh", "nix", "npm", "npx"]) {
    chmodSync(join(bin, name), 0o755);
  }

  const path = `${bin}:${process.env.PATH ?? "/usr/bin:/bin"}`;
  const env = {
    ...process.env,
    PATH: path,
    HOME: home,
    CARGO_RECORD: cargoRecord,
    CARGO_PATH_RECORD: cargoPathRecord,
    GH_RECORD: ghRecord,
    NIX_RECORD: nixRecord,
    NPX_RECORD: npxRecord,
    FAKE_TOOL_PATH: path,
    FAKE_LOCAL_BUILD_RESULT: result,
    FAKE_CARGO_STATUS: String(cargoStatus),
    FAKE_NIX_CHATTER: nixChatter ? "1" : "0",
    KANDELO_NIX_BIN: join(bin, "nix"),
  };

  return {
    bin,
    cargoPathRecord,
    cargoRecord,
    env,
    ghRecord,
    nixRecord,
    npxRecord,
  };
}

function successfulSummary(): string {
  return [
    "Local build succeeded",
    "  Nodes:      3/3",
    "  Cache hits: 2",
    "  Built:      1",
    "  Products:   1/1",
    "  Output:     local-binaries/source-only-v1",
    "",
  ].join("\n");
}

// `./run.sh local-build` builds through setup's runner: `bootstrap packages`
// is the same engine step setup runs, so the two always build the same tree.
function expectedCargoArgs(...selection: string[]): string[] {
  return [
    "run",
    "--release",
    "-p",
    "xtask",
    "--target",
    "fixture-host-target",
    "--",
    "bootstrap",
    "packages",
    "--jobs",
    "16",
    ...selection,
  ];
}

describe("run.sh local-build", () => {
  it("keeps dev-shell preparation chatter out of the machine result", () => {
    const fixture = makeFixture(successfulResult, 0, true);
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build", "--json"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: fixture.env,
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toBe(`${successfulResult}\n`);
    expect(result.stderr).toContain("fixture nix preparation warning");
    expect(result.stdout).not.toContain("fixture dev-shell banner");
  });

  it("re-enters the current dev shell before trusting an inherited marker", () => {
    const fixture = makeFixture();
    const poisonBin = join(fixture.bin, "..", "poison-bin");
    const poisonRecord = join(fixture.bin, "..", "poison-cargo.calls");
    mkdirSync(poisonBin);
    writeFileSync(
      join(poisonBin, "cargo"),
      `#!/usr/bin/env bash
printf 'called\n' >> "$POISON_CARGO_RECORD"
exit 92
`,
    );
    chmodSync(join(poisonBin, "cargo"), 0o755);

    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          PATH: `${poisonBin}:${fixture.env.PATH}`,
          KANDELO_DEV_SHELL_TOOL_PATH: `${poisonBin}:${fixture.env.PATH}`,
          POISON_CARGO_RECORD: poisonRecord,
        },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toBe(successfulSummary());
    expect(readFileSync(fixture.nixRecord, "utf8")).toBe("call\ncall\n");
    expect(() => readFileSync(poisonRecord, "utf8")).toThrow();
    expect(readFileSync(fixture.cargoPathRecord, "utf8")).toBe(
      `${fixture.env.PATH}\n`,
    );
  });

  it("re-enters the declared dev shell when direnv is active", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH,
        },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toBe(successfulSummary());
    expect(
      readFileSync(fixture.cargoRecord, "utf8").trim().split("\n"),
    ).toEqual(expectedCargoArgs());
    expect(readFileSync(fixture.nixRecord, "utf8")).toBe("call\ncall\n");
  });

  it("enters the declared dev shell when direnv is not active", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          KANDELO_DEV_SHELL_TOOL_PATH: "",
        },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toBe(successfulSummary());
    expect(
      readFileSync(fixture.cargoRecord, "utf8").trim().split("\n"),
    ).toEqual(expectedCargoArgs());
    expect(readFileSync(fixture.nixRecord, "utf8")).toBe("call\ncall\n");
  });

  it("builds every supported package with --all", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build", "--all"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: { ...fixture.env, KANDELO_DEV_SHELL_TOOL_PATH: "" },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toBe(successfulSummary());
    expect(
      readFileSync(fixture.cargoRecord, "utf8").trim().split("\n"),
    ).toEqual(expectedCargoArgs("--all-packages"));
  });

  it("preserves the canonical machine result with --json", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build", "--json"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH,
        },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toBe(`${successfulResult}\n`);
  });

  it("passes optional shell packages to the engine step", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [
        join(repoRoot, "run.sh"), "local-build", "--with-package-group", "compilers-extra",
        "--with-package=zig-browser-bundle", "--all",
      ],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: { ...fixture.env, KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(
      readFileSync(fixture.cargoRecord, "utf8").trim().split("\n"),
    ).toEqual(expectedCargoArgs(
      "--all-packages",
      "--with-package-group", "compilers-extra",
      "--with-package", "zig-browser-bundle",
    ));
  });

  it("refuses an optional package flag without a value", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build", "--with-package"],
      { cwd: repoRoot, encoding: "utf8", env: fixture.env },
    );

    expect(result.status).toBe(2);
    expect(result.stderr).toContain("--with-package requires a value");
    expect(() => readFileSync(fixture.cargoRecord, "utf8")).toThrow();
  });

  it("summarizes failed and blocked nodes without hiding failure", () => {
    const fixture = makeFixture(failedResult, 1);
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "local-build"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH,
        },
      },
    );

    expect(result.status).toBe(1);
    expect(result.stdout).toBe(
      [
        "Local build failed",
        "  Nodes:      1/3",
        "  Cache hits: 1",
        "  Built:      0",
        "  Products:   0/1",
        "  Failed:     1",
        "  Blocked:    1",
        "  Output:     local-binaries/source-only-v1",
        "",
      ].join("\n"),
    );
  });
});

describe("run.sh browser", () => {
  it("serves the completed SourceOnly projection without legacy fetching", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "browser"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          KANDELO_PAGES_PRODUCT_MAP: "/legacy/pages-map.json",
          KANDELO_PAGES_VFS_ASSET_GROUP_DIR: "/legacy/vfs-group",
          KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH,
        },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(result.stdout).toContain(successfulSummary());
    expect(
      readFileSync(fixture.cargoRecord, "utf8").trim().split("\n"),
    ).toEqual(expectedCargoArgs());
    expect(readFileSync(fixture.npxRecord, "utf8")).toBe(
      [
        "policy=source-only-v1",
        `root=${join(repoRoot, "local-binaries/source-only-v1")}`,
        "product-map=<unset>",
        "asset-group=<unset>",
        "arg=vite",
        "end",
        "",
      ].join("\n"),
    );
    expect(readFileSync(fixture.nixRecord, "utf8")).toBe("call\ncall\n");
  });

  it("builds optional shell packages and gives Vite the other arguments", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "browser", "--with-package-group", "compilers-extra", "--port", "5199"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: { ...fixture.env, KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH },
      },
    );

    expect(result.status, result.stderr || result.stdout).toBe(0);
    expect(
      readFileSync(fixture.cargoRecord, "utf8").trim().split("\n"),
    ).toEqual(expectedCargoArgs("--with-package-group", "compilers-extra"));
    expect(readFileSync(fixture.npxRecord, "utf8")).toContain("arg=vite\narg=--port\narg=5199\nend\n");
  });

  it("rejects the retired PR-staging browser selection before remote access", () => {
    const fixture = makeFixture();
    const result = spawnSync(
      "/bin/bash",
      [join(repoRoot, "run.sh"), "--pr-staging", "browser"],
      {
        cwd: repoRoot,
        encoding: "utf8",
        env: {
          ...fixture.env,
          KANDELO_DEV_SHELL_TOOL_PATH: fixture.env.PATH,
        },
      },
    );

    expect(result.status).toBe(2);
    expect(result.stderr).toContain(
      "browser commands use local SourceOnly builds",
    );
    expect(() => readFileSync(fixture.ghRecord, "utf8")).toThrow();
  });
});
