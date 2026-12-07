import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

// The worktree's partial shell with the optional Fortran compiler
// (`./run.sh partial shell flang-browser-bundle kandelo-sdk-browser-bundle`).
// Flang is never in the canonical shell.
const repo = resolve(import.meta.dirname, "../../..");
const manifestPath = resolve(repo, "local-binaries/partial/partial.json");
const manifest: { selection: string[] } | null = existsSync(manifestPath)
  ? JSON.parse(readFileSync(manifestPath, "utf8")) : null;
const tools = ["flang-browser-bundle", "kandelo-sdk-browser-bundle"];
const available = tools.every(name => manifest?.selection.includes(name));
if (!available && process.env.KANDELO_REQUIRE_GUEST_FORTRAN === "1") {
  throw new Error(`Build the partial shell with ${tools.join(", ")}`);
}

function quote(value: string): string {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

const fixtures = resolve(repo, "packages/registry/flang/fixtures");

test("the partial shell compiles, links and runs Fortran through its login terminal", async ({ page }) => {
  test.skip(!available, "requires the partial shell with the optional Fortran compiler");
  test.setTimeout(1_200_000);
  // Engine limits, such as the native call stack, are reported by workers.
  const diagnostics: string[] = [];
  page.on("console", (message) => { if (message.type() === "error") diagnostics.push(message.text()); });
  await page.goto("/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  try {
    // Written as maker through the real shell, built with the image's tools
    // and the app's lazy archives: Flang compiles, the C/C++ SDK links.
    const seed = ["set -eu", "mkdir -p /home/maker/fortran-smoke", "cd /home/maker/fortran-smoke"];
    for (const name of ["interop.c", "smoke.f90"]) {
      seed.push(`printf '%s' ${quote(readFileSync(resolve(fixtures, name), "utf8"))} > ${name}`);
    }
    await runTerminalCommand(page, seed.join("\n"));
    const inProject = (command: string) => `cd /home/maker/fortran-smoke && ${command}`;
    await runTerminalCommand(page, inProject("command -v flang && flang --version"), /\/usr\/bin\/flang[\s\S]*flang version 23\.1\.3/, 600_000);
    await runTerminalCommand(page, inProject("cc -c interop.c -o interop.o"), undefined, 600_000);
    await runTerminalCommand(page, inProject("flang smoke.f90 interop.o -o fortran-smoke"), undefined, 900_000);
    const run = await runTerminalCommand(page, inProject("./fortran-smoke"), "fortran-spike-ok 42");
    expect(run.output).toMatch(/^fortran-spike-ok 42$/m);
  } finally {
    await test.info().attach("worker diagnostics", { body: diagnostics.join("\n"), contentType: "text/plain" });
  }
});
