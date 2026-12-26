import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect } from "@playwright/test";
import { pythonForkExpected, pythonForkScript } from "../../../host/test/fixtures/python-fork-resume";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

// The shell image's CPython forking from the login terminal, in each
// browser. The package profile chooses replay or on-demand resume
// (docs/package-management.md); the cases hold for either. Runs against the
// worktree's partial image (`./run.sh partial shell python-browser-bundle`).
const manifestPath = resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json");
const manifest: { selection: string[] } | null = existsSync(manifestPath)
  ? JSON.parse(readFileSync(manifestPath, "utf8")) : null;

test("CPython forks with os.fork and subprocess from the login terminal", async ({ page }) => {
  test.skip(!manifest?.selection.includes("python-browser-bundle"), "requires a partial shell image with CPython");
  test.setTimeout(300_000);
  await page.goto("/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=shell");
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  // The terminal's rows carry no line breaks, so the guest compares its own
  // output and prints one verdict, or the output it got instead.
  await runTerminalCommand(page, [
    "cat > /tmp/python-fork-check.py <<'KANDELO_PY'",
    pythonForkScript,
    "KANDELO_PY",
    "read -r -d '' expected <<'KANDELO_EXPECTED'",
    pythonForkExpected,
    "KANDELO_EXPECTED",
    "got=$(python3 /tmp/python-fork-check.py 2>&1)",
    'if [ "$got" = "$expected" ]; then echo python-fork-ok; else printf "%s\\n" "$got"; exit 1; fi',
  ].join("\n"), "python-fork-ok", 240_000);
});
