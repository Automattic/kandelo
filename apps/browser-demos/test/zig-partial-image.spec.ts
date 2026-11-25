import { resolve } from "node:path";
import { expect } from "@playwright/test";
import {
  zigPartialManifest, zigProjectDirectory, zigProjectOutput, zigProjectSeedCommand, zigProjectSteps,
} from "../../../host/test/fixtures/zig-in-guest";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

const imageKind = process.env.KANDELO_ZIG_SHELL_IMAGE ?? "partial";
if (imageKind !== "partial" && imageKind !== "canonical") throw new Error("KANDELO_ZIG_SHELL_IMAGE must be partial or canonical");
const available = imageKind === "canonical" || zigPartialManifest(resolve(import.meta.dirname, "../../..")) !== null;
if (!available && process.env.KANDELO_REQUIRE_GUEST_ZIG === "1") {
  throw new Error("Build the partial shell with zig-toolchain, kandelo-sdk-browser-bundle and wasm-fork-instrument");
}

test(`the ${imageKind} shell builds and runs Zig programs through its login terminal`, async ({ page, browserName }) => {
  test.skip(!available, "requires the partial shell with the Zig tools");
  test.setTimeout(1_800_000);
  // Engine limits (such as the native call stack) are reported by workers.
  const diagnostics: string[] = [];
  page.on("console", (message) => { if (message.type() === "error") diagnostics.push(message.text()); });
  await page.goto(imageKind === "canonical" ? "/?profile=shell" : "/?vfs=%2F%40kandelo-partial%2Fimage.vfs.zst&profile=shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  // The project is written and built as maker through the real shell, with
  // the image's installed tools and the app's lazy archives.
  await runTerminalCommand(page, zigProjectSeedCommand());
  const inProject = (command: string) => `cd ${zigProjectDirectory} && ${command}`;
  const [version, buildExe, runExe, zigBuild, runBuilt] = zigProjectSteps;
  await runTerminalCommand(page, inProject(version!), "0.17.1", 600_000);
  await runTerminalCommand(page, inProject(buildExe!), undefined, 900_000);
  await runTerminalCommand(page, inProject(runExe!), zigProjectOutput);
  if (browserName === "webkit") {
    // Compiling the build runner recurses deeper than the bundled engine's
    // native Wasm call stack, as Clang's template instantiation does
    // (docs/browser-support.md "Compiler engine limits"). Check that exact
    // boundary rather than accepting another failure or claiming success.
    await runTerminalCommand(page,
      `cd ${zigProjectDirectory} && zig build -j1 2>&1 | cat; printf '%s %s\\n' zig-build-status "\${PIPESTATUS[0]}"`,
      "zig-build-status 139", 1_200_000);
    expect(diagnostics.some((line) =>
      line.includes("[process-worker] Kernel worker failed: Maximum call stack size exceeded") &&
      line.includes('argv=["zig","build","-j1"]')), "WebKit must report the diagnosed native stack exhaustion").toBe(true);
    return;
  }
  await runTerminalCommand(page, inProject(zigBuild!), undefined, 1_200_000);
  await runTerminalCommand(page, inProject(runBuilt!), zigProjectOutput);
});
