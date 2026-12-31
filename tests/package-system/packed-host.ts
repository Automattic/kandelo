import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

import { resolveRootfsArtifact } from "../../host/src/owner/node/computer";
import { resolveBinary } from "../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../host/test/support/compile-sdk-fixture";

const repoRoot = resolve(import.meta.dirname, "../..");

/**
 * Build and pack the host package, and install it in a project of its own
 * outside this repository, as somebody who uses Kandelo has it.
 */
export function installPackedHost(): { consumer: string; remove(): void } {
  const root = mkdtempSync(join(tmpdir(), "kandelo-packed-host-"));
  try {
    const host = join(root, "source/host");
    mkdirSync(host, { recursive: true });
    // WHY: the build cleans its output directory. Test files run at the same
    // time, so a build in the checkout could take away the Worker entry that
    // another test's computer uses.
    for (const name of [
      "src", "scripts", "package-lock.json", "package.json", "tsconfig.json", "tsup.config.ts",
      // The build generates the ABI constants unless they are current. Those just
      // copied are: Vitest's and Playwright's configurations see to that before
      // any test. With this it need not build xtask here.
      ".bindings-stamp",
    ]) cpSync(join(repoRoot, "host", name), join(host, name), { recursive: true });
    for (const sources of ["crates", "libc", "tools", "packages", "web-libs"]) {
      symlinkSync(join(repoRoot, sources), join(root, "source", sources), "dir");
    }
    symlinkSync(join(repoRoot, "host/node_modules"), join(host, "node_modules"), "dir");
    execFileSync("npm", ["run", "build"], { cwd: host, stdio: "pipe" });

    mkdirSync(join(host, "wasm"));
    cpSync(resolveBinary("kernel.wasm"), join(host, "wasm/kernel.wasm"));
    // It has two names: a build of all packages has it as a program.
    cpSync(resolveRootfsArtifact().selectedPath, join(host, "wasm/rootfs.kandelo-disk"));
    const [packed] = JSON.parse(execFileSync(
      "npm", ["pack", "--ignore-scripts", "--json"], { cwd: host, encoding: "utf8" },
    )) as Array<{ filename: string }>;
    execFileSync("tar", ["-xzf", join(host, packed!.filename)], { cwd: root });

    const consumer = join(root, "consumer");
    const { name, dependencies } = JSON.parse(readFileSync(join(root, "package/package.json"), "utf8")) as {
      name: string; dependencies: Record<string, string>;
    };
    mkdirSync(join(consumer, "node_modules"), { recursive: true });
    cpSync(join(root, "package"), join(consumer, "node_modules", name), { recursive: true });
    for (const dependency of Object.keys(dependencies)) {
      const installed = join(consumer, "node_modules", dependency);
      mkdirSync(dirname(installed), { recursive: true });
      symlinkSync(join(repoRoot, "host/node_modules", dependency), installed, "dir");
    }
    writeFileSync(join(consumer, "package.json"), '{"name":"packed-host-consumer","private":true,"type":"module"}\n');
    writeFileSync(join(consumer, "use.js"), useOfAComputer);
    const greeting = compileSdkFixture(new URL("fixtures/greeting.c", import.meta.url), [], { forkInstrument: true });
    try { cpSync(greeting.programPath, join(consumer, "greeting.wasm")); } finally { greeting.cleanup(); }
    return { consumer, remove: () => rmSync(root, { recursive: true, force: true }) };
  } catch (error) {
    rmSync(root, { recursive: true, force: true });
    throw error;
  }
}

/** What both an application on Node.js and a page do with a computer. */
const useOfAComputer = `
export async function use(computer, program) {
  const text = bytes => new TextDecoder().decode(bytes);
  try {
    await computer.start({ from: "default" });
    await computer.writeFileToVfs("/tmp/name", new TextEncoder().encode("package"));
    const { exit } = await computer.spawn(program, ["greeting", "/tmp/name", "/tmp/greeting"]);
    const status = await exit;
    const names = (await computer.readDirFromVfs("/tmp")).map(entry => entry.name).sort();
    return { status, greeting: text(await computer.readFileFromVfs("/tmp/greeting")), names };
  } finally {
    await computer.destroy();
  }
}
`;

export const RESULT_OF_USE = { status: 0, greeting: "hello package", names: ["greeting", "name"] };
