import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import {
  extendedShellImage, SWIFT_SMOKE_OUTPUT, swiftSmokeProbe,
} from "../../../host/test/fixtures/optional-shell-compilers";

// Swift in the app's own shell computer, built with the optional compiler
// (`./run.sh local-build --with-package-group compilers-extra`) and run with
// KANDELO_EXTENDED_SHELL=1. swift-in-guest.spec.ts boots a kernel of its own,
// whose emptier I/O budget hid a link failure in the shell: the 47 MB output
// is written through a shared mapping while the disk journal fills repeatedly.
const repo = resolve(import.meta.dirname, "../../..");
const available = process.env.KANDELO_EXTENDED_SHELL === "1"
  && extendedShellImage(repo)?.optional.includes("swift-browser-bundle") === true;

test("the shell compiles, links and runs a Swift program", async ({ page }) => {
  test.skip(!available, "requires the shell built with the optional Swift compiler");
  test.setTimeout(900_000);
  await gotoComputerOrSkip(page, "shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
  const { output } = await runTerminalCommand(page, `cd /home/maker; set -e\n${swiftSmokeProbe(repo)}`, undefined, 600_000);
  for (const expected of SWIFT_SMOKE_OUTPUT) expect(output).toMatch(expected);
  // The kernel records every mapped write it had to give up on.
  const losses = await runTerminalCommand(page, "cat /proc/kandelo/writeback_losses");
  expect(losses.output).toMatch(/total 0/);
});
