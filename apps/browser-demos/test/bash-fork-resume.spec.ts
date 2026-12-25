import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect } from "@playwright/test";
import { bashForkExpected, bashForkScript } from "../../../host/test/fixtures/bash-fork-resume";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

// The shell image's bash forking from its login terminal, in each browser.
// The package profile chooses replay or on-demand resume
// (docs/package-management.md); the cases hold for either. Runs against the
// worktree's partial image (`./run.sh partial shell bash`).
const manifestPath = resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json");
const manifest = existsSync(manifestPath) ? JSON.parse(readFileSync(manifestPath, "utf8")) as { image: string } : null;

test("bash forks subshells and substitutions from its login terminal", async ({ page }) => {
  test.skip(manifest?.image !== "shell", "requires a partial shell image (./run.sh partial shell bash)");
  test.setTimeout(300_000);
  await page.goto("/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  // The terminal's rows carry no line breaks, so the guest compares its own
  // output and prints one verdict, or the output it got instead.
  const check = [
    "read -r -d '' expected <<'KANDELO_EXPECTED'",
    bashForkExpected,
    "KANDELO_EXPECTED",
    `got=$( {\n${bashForkScript}\n} 2>&1 )`,
    'if [ "$got" = "$expected" ]; then echo bash-fork-ok; else printf "%s\\n" "$got"; exit 1; fi',
  ].join("\n");
  await runTerminalCommand(page, check, "bash-fork-ok", 240_000);
  // The same cases in a memory group of their own, as a user starts one:
  // the group runs the image's shared-memory variant of bash. The recursive
  // substitution holds about ten shells at once, more than the utility's
  // default 64 MiB budget fits (it then fails with ENOMEM, as it should).
  await runTerminalCommand(page, [
    "cat > /tmp/bash-fork-check.sh <<'KANDELO_CHECK'",
    check,
    "KANDELO_CHECK",
    "kandelo-memgroup --new --memory 512M -- /bin/bash /tmp/bash-fork-check.sh",
  ].join("\n"), "bash-fork-ok", 240_000);
});
