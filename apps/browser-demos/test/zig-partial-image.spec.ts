import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";
import { gotoMachineOrSkip } from "./support/kandelo-machine";
import { extendedShellImage } from "../../../host/test/fixtures/optional-shell-compilers";

// The worktree's partial shell with the optional Zig compiler
// (`./run.sh partial shell zig-browser-bundle kandelo-sdk-browser-bundle
// wasm-fork-instrument`). Zig is never in the canonical shell.
const repo = resolve(import.meta.dirname, "../../..");
const manifestPath = resolve(repo, "local-binaries/partial/partial.json");
const manifest: { selection: string[] } | null = existsSync(manifestPath)
  ? JSON.parse(readFileSync(manifestPath, "utf8")) : null;
const tools = ["zig-browser-bundle", "kandelo-sdk-browser-bundle", "wasm-fork-instrument"];
// KANDELO_EXTENDED_SHELL=1 runs it on the standard shell machine instead,
// built with the compiler (`./run.sh local-build --with-package-group
// compilers-extra`, docs/package-management.md "Optional shell packages").
const fullImage = process.env.KANDELO_EXTENDED_SHELL === "1";
const available = fullImage
  ? extendedShellImage(repo)?.optional.includes("zig-browser-bundle") === true
  : tools.every(name => manifest?.selection.includes(name));
if (!available && process.env.KANDELO_REQUIRE_GUEST_ZIG === "1") {
  throw new Error(fullImage
    ? "Build the shell with ./run.sh local-build --with-package zig-browser-bundle"
    : `Build the partial shell with ${tools.join(", ")}`);
}

function quote(value: string): string {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

const smoke = resolve(repo, "sdk/zig/guest/smoke");
const output = "zig build inside Kandelo passed";

test("the partial shell builds and runs Zig programs through its login terminal", async ({ page, browserName }) => {
  test.skip(!available, fullImage ? "requires the shell built with the optional Zig compiler" : "requires the partial shell with the optional Zig compiler");
  test.setTimeout(1_800_000);
  // Engine limits, such as the native call stack, are reported by workers.
  const diagnostics: string[] = [];
  page.on("console", (message) => { if (message.type() === "error") diagnostics.push(message.text()); });
  if (fullImage) await gotoMachineOrSkip(page, "shell");
  else await page.goto("/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  try {
    // Written as maker through the real shell, built with the image's tools
    // and the app's lazy archives.
    const seed = ["set -eu", "mkdir -p /home/maker/zig-smoke", "cd /home/maker/zig-smoke"];
    for (const name of ["main.zig", "build.zig"]) {
      seed.push(`printf '%s' ${quote(readFileSync(resolve(smoke, name), "utf8"))} > ${name}`);
    }
    await runTerminalCommand(page, seed.join("\n"));
    // Zig draws a progress display on a terminal, which redraws over the
    // command's own output; a pipe turns it off and pipefail keeps the status.
    const inProject = (command: string) => `set -o pipefail; cd /home/maker/zig-smoke && ${command} 2>&1 | cat`;
    await runTerminalCommand(page, inProject("command -v zig"), "/usr/bin/zig");
    await runTerminalCommand(page, inProject("zig version"), "0.17.1", 600_000);
    await runTerminalCommand(page, inProject("zig build-exe main.zig -femit-bin=main.wasm"), undefined, 900_000);
    await runTerminalCommand(page, inProject("./main.wasm"), output);
    if (browserName === "webkit") {
      // Compiling the build runner recurses deeper than WebKit's native Wasm
      // call stack allows (docs/browser-support.md, "Engine stack depth").
      // Check that exact boundary rather than accepting another failure.
      await runTerminalCommand(page,
        `cd /home/maker/zig-smoke && zig build -j1 2>&1 | cat; printf '%s %s\\n' zig-build-status "\${PIPESTATUS[0]}"`,
        "zig-build-status 139", 1_200_000);
      expect(diagnostics.some((line) =>
        line.includes("[process-worker] Kernel worker failed: Maximum call stack size exceeded") &&
        line.includes('argv=["zig","build","-j1"]')), "WebKit must report native stack exhaustion").toBe(true);
      return;
    }
    await runTerminalCommand(page, inProject("zig build -j1"), undefined, 1_200_000);
    await runTerminalCommand(page, inProject("./zig-out/bin/guest-zig-smoke.wasm"), output);
  } finally {
    await test.info().attach("worker diagnostics", { body: diagnostics.join("\n"), contentType: "text/plain" });
  }
});
