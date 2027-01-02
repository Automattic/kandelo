import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import { configureNewComputer } from "./support/computer-library";
import { runTerminalCommand } from "./support/terminal-command";

async function terminalText(page: Page): Promise<string> {
  return page.locator(".xterm-rows").first().evaluate((node) => node.textContent ?? "");
}

async function waitForReady(page: Page, timeout = 180_000) {
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout });
}

async function waitForPrompt(page: Page, timeout = 120_000) {
  await expect
    .poll(() => terminalText(page), { timeout })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
}

async function dismissDockPopover(page: Page) {
  // Opening the demo guide raises a full-screen dismiss layer that swallows
  // pointer events (a real user's next click merely closes the popover).
  // Close it so the click below reaches the terminal surface.
  const layer = page.locator(".kdock-popover-dismiss-layer");
  if (await layer.count()) {
    await layer.first().click({ force: true }).catch(() => {});
  }
}

async function runTerminalLine(page: Page, command: string) {
  // WHY: this smoke intentionally tests raw WebKit input plus a persistent
  // parent-shell prompt; callers split success tokens so echo cannot match.
  await dismissDockPopover(page);
  await page.locator(".kshell-host").first().click();
  const terminalInput = page.getByRole("textbox", { name: "Terminal input" }).first();
  if (await terminalInput.count()) {
    await terminalInput.focus();
  }
  await page.keyboard.insertText(command);
  await page.waitForTimeout(250);
  await page.keyboard.press("Enter");
}

test("Kandelo shell demo boots and accepts terminal input in WebKit", async ({
  browserName,
  page,
}) => {
  test.skip(browserName !== "webkit", "WebKit-only Safari compatibility smoke");
  test.setTimeout(240_000);

  await gotoComputerOrSkip(page, "shell");
  await waitForReady(page);
  await expect(page.locator(".xterm-rows").first()).toBeVisible({ timeout: 120_000 });
  await waitForPrompt(page);

  await runTerminalLine(
    page,
    "printf 'KANDELO_%s\\n' 'WEBKIT_OK'; export PS1='KANDELO_''WEBKIT_OK $ '",
  );

  await expect
    .poll(() => terminalText(page), { timeout: 120_000 })
    .toContain("KANDELO_WEBKIT_OK");
});

test("Kandelo WebKit tears down Node before launching another demo", async ({
  browserName,
  page,
}) => {
  test.skip(browserName !== "webkit", "WebKit-only Safari compatibility smoke");
  test.setTimeout(420_000);

  const runtimeErrors: string[] = [];
  page.on("console", (msg) => {
    const text = msg.text();
    if (/Out of Memory|RangeError|RuntimeError|Kernel worker error|TAR_ENTRY_ERROR|EACCES/i.test(text)) {
      runtimeErrors.push(`${msg.type()}: ${text}`);
    }
  });
  page.on("pageerror", (err) => runtimeErrors.push(`pageerror: ${err.message}`));

  await gotoComputerOrSkip(page, "node");
  await waitForReady(page, 240_000);
  await runTerminalCommand(page, `node <<'NODE'
const { Worker } = require('node:worker_threads');
const shared = new Int32Array(new SharedArrayBuffer(4));
const worker = new Worker(
  "Atomics.store(new Int32Array(require('node:worker_threads').workerData), 0, 7)",
  { eval: true, workerData: shared.buffer },
);
worker.once('exit', code => {
  if (code !== 0) throw new Error('worker failed: ' + code);
  console.log('worker', Atomics.load(shared, 0));
});
NODE`, "worker 7", 120_000);
  await runTerminalLine(page, `rm -rf node_modules package-lock.json /tmp/.npm-cache && printf '%s\\n' '{"name":"demo","version":"0.0.1"}' > package.json && npm install cowsay && ./node_modules/.bin/cowsay Kandelo`);
  await expect
    .poll(() => terminalText(page), { timeout: 300_000 })
    .toContain("< Kandelo >");

  await configureNewComputer(page, "shell");
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await waitForReady(page, 180_000);
  await expect(page.locator(".xterm-rows").first()).toBeVisible({ timeout: 120_000 });
  await waitForPrompt(page);

  await runTerminalLine(
    page,
    "printf 'KANDELO_%s\\n' 'WEBKIT_SWITCH_OK'; export PS1='KANDELO_''WEBKIT_SWITCH_OK $ '",
  );

  await expect
    .poll(() => terminalText(page), { timeout: 120_000 })
    .toContain("KANDELO_WEBKIT_SWITCH_OK");
  expect(runtimeErrors).toEqual([]);
});

test("Kandelo WordPress SQLite renders in WebKit without COEP redirect failures", async ({
  browserName,
  page,
}) => {
  test.skip(browserName !== "webkit", "WebKit-only Safari compatibility smoke");
  test.setTimeout(300_000);

  const isolationErrors: string[] = [];
  page.on("console", (msg) => {
    const text = msg.text();
    if (/Cross-Origin-Embedder-Policy|Redirection was blocked|CORS/i.test(text)) {
      isolationErrors.push(`${msg.type()}: ${text}`);
    }
  });
  page.on("pageerror", (err) => {
    if (/Cross-Origin-Embedder-Policy|Redirection was blocked|CORS/i.test(err.message)) {
      isolationErrors.push(`pageerror: ${err.message}`);
    }
  });
  page.on("requestfailed", (request) => {
    const errorText = request.failure()?.errorText ?? "";
    if (/Cross-Origin-Embedder-Policy|Redirection was blocked|CORS/i.test(errorText)) {
      isolationErrors.push(`requestfailed: ${request.url()} ${errorText}`);
    }
  });

  await gotoComputerOrSkip(page, "wordpress-sqlite");
  await page.waitForSelector('iframe[title="WordPress SQLite"]', { timeout: 240_000 });
  const frame = page.frameLocator('iframe[title="WordPress SQLite"]');
  await expect(frame.locator("body")).toContainText(/WordPress on Kandelo|Hello world/i, {
    timeout: 240_000,
  });
  await expect(frame.locator("form#setup, form#language-chooser")).toHaveCount(0);
  expect(isolationErrors).toEqual([]);
});
