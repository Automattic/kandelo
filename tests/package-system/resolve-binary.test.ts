/** The shell entry points around `xtask resolve-artifacts`. */
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";

const scripts = join(import.meta.dirname, "../../scripts");
let repo: string;

beforeEach(() => {
  repo = realpathSync(mkdtempSync(join(tmpdir(), "kandelo-resolve-binary-")));
  write("Cargo.toml", "[workspace]\n");
  write("package.json", '{"name":"kandelo"}');
});

afterEach(() => rmSync(repo, { recursive: true, force: true }));

function write(path: string, contents: string, mode = 0o644): string {
  const file = join(repo, path);
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, contents);
  chmodSync(file, mode);
  return file;
}

function resolveBinary(...args: string[]) {
  return spawnSync("bash", [join(scripts, "resolve-binary.sh"), ...args], {
    encoding: "utf8",
    env: {
      ...process.env,
      WASM_POSIX_BINARY_RESOLVER_REPO_ROOT: repo,
      WASM_POSIX_RESOLUTION_POLICY: "",
      WASM_POSIX_DEPS_REGISTRY: "",
    },
  });
}

it("prints one path per request, or none and the reason", () => {
  const local = write("local-binaries/a.bin", "a");
  const downloaded = write("binaries/b.bin", "b");
  const both = resolveBinary("b.bin", "a.bin");
  expect(both.status, both.stderr).toBe(0);
  expect(both.stdout).toBe(`${downloaded}\n${local}\n`);

  const missing = resolveBinary("a.bin", "none.bin");
  expect(missing).toMatchObject({ status: 1, stdout: "" });
  expect(missing.stderr).toContain("Binary not found: none.bin");
});

it("finds a candidate without judging it", () => {
  write("host/wasm/rootfs.kandelo-disk", "image");
  expect(resolveBinary("--check-candidates", "none.bin", "rootfs.kandelo-disk").status).toBe(0);
  expect(resolveBinary("--check-candidates", "none.bin")).toMatchObject({
    status: 1, stderr: expect.stringContaining("No artifact candidate for none.bin"),
  });
});

it("prefers the packaged browser root image to one at the root of a tree", () => {
  const legacy = write("host/wasm/rootfs.kandelo-disk", "image");
  expect(resolveBinary("--browser-rootfs").stdout).toBe(`${legacy}\n`);
  const packaged = write("local-binaries/programs/wasm32/rootfs.kandelo-disk", "image");
  expect(resolveBinary("--browser-rootfs").stdout).toBe(`${packaged}\n`);
});

it("builds xtask in the dev shell and ignores what the shell prints", () => {
  const script = join(repo, "scripts/prepare-xtask.sh");
  write("scripts/dev-shell.sh", '#!/bin/sh\necho banner\nKANDELO_DEV_SHELL_TOOL_PATH=1 exec "$@"\n');
  copyFileSync(join(scripts, "prepare-xtask.sh"), script);
  write("tools/rustc", "#!/bin/sh\necho 'host: test-host'\n", 0o755);
  write("tools/cargo", `#!/bin/sh
echo compiling
[ -z "\${CC+set}" ] || exit 1
[ -n "$BUILD_NOTHING" ] || { mkdir -p target/program-index-checker/test-host/release
  touch target/program-index-checker/test-host/release/xtask; }
`, 0o755);
  const prepare = (env: NodeJS.ProcessEnv) =>
    spawnSync("bash", [script], {
      encoding: "utf8",
      env: { PATH: `${join(repo, "tools")}:${process.env.PATH}`, CC: "clang", ...env },
    });

  expect(prepare({ BUILD_NOTHING: "1" })).toMatchObject({
    status: 1, stderr: expect.stringContaining("not a regular file"),
  });
  const xtask = join(repo, "target/program-index-checker/test-host/release/xtask");
  expect(prepare({})).toMatchObject({ status: 0, stdout: `${xtask}\n` });
  expect(prepare({ KANDELO_DEV_SHELL_TOOL_PATH: "1" }).stdout).toBe(`${xtask}\n`);
  expect(prepare({ WASM_POSIX_XTASK_BIN: "tools/cargo" }).stdout).toBe(`${join(repo, "tools/cargo")}\n`);
});
