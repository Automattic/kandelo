// Network acceptance: exercise the shipped launcher/catalog from the normal
// shell image. Deterministic download/integrity/cache checks live in the
// package's Node tests; this test intentionally uses the real upstream URLs.
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { findRepoRoot } from "../../../host/src/shared/binary-resolver";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import { quitDosAndCheck } from "./support/dos-exit";
import { DEFAULT_BROWSER_CORS_PROXY_CONFIG } from "../lib/browser-cors-proxy";
import { corsProxyFetchUrl } from "../../../host/src/networking/cors-proxy-url";

test("Keen catalog archive verifies through the public browser proxy @slow", async ({ page }) => {
  test.setTimeout(90_000);
  const catalog = readFileSync(join(findRepoRoot(), "packages/registry/dosbox-pure/games.tsv"), "utf8");
  const keenEntry = catalog.split("\n").find(line => line.startsWith("keen1\t"));
  if (!keenEntry) throw new Error("Missing keen1 in the DOS game catalog");
  const [, size, hash, url] = keenEntry.split("\t");
  // The public proxy admits the deployed origin, not loopback origins. Serve
  // only a blank fixture here; no deployed app or computer is loaded or changed.
  const fixtureUrl = "https://kandelo.dev/__catalog-network-fixture__.html";
  await page.route(fixtureUrl, route => route.fulfill({
    contentType: "text/html",
    body: "<!doctype html><title>Catalog network fixture</title>",
  }));
  await page.goto(fixtureUrl);
  // Node's request client does not send browser identity headers. The public
  // relay forwards those headers, and SourceForge answered them with HTML 200.
  const result = await page.evaluate(async (url) => {
    const response = await fetch(url, { signal: AbortSignal.timeout(60_000) });
    const bytes = await response.arrayBuffer();
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    return {
      status: response.status,
      size: bytes.byteLength,
      hash: Array.from(new Uint8Array(digest), value => value.toString(16).padStart(2, "0")).join(""),
    };
  }, corsProxyFetchUrl(DEFAULT_BROWSER_CORS_PROXY_CONFIG.url, url));
  expect(result).toEqual({ status: 200, size: Number(size), hash });
});

test("dos-play fetches the three freely licensed DOS demos @slow", async ({ page }) => {
  test.setTimeout(600_000);
  const terminal = page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").first();
  const terminalText = () => terminal.textContent().then(value => value ?? "");
  const prompt = /maker@[^:\s]+:[^\r\n]*\$\s*$/;
  await gotoComputerOrSkip(page, "shell");
  await expect(terminal).toBeVisible({ timeout: 180_000 });
  await expect.poll(terminalText, { timeout: 180_000 }).toMatch(prompt);
  const screenshots = join(findRepoRoot(), ".scratch/dos-play");
  mkdirSync(screenshots, { recursive: true });
  for (const id of ["dosdefender", "vitetris", "anarch"]) {
    await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-screen").first().click();
    await page.keyboard.insertText(`dos-play ${id}`);
    await page.keyboard.press("Enter");
    const canvas = page.locator("canvas.kframebuffer-canvas").first();
    try {
      await expect(canvas).toBeVisible({ timeout: 180_000 });
      await expect.poll(() => canvas.evaluate((element: HTMLCanvasElement) => {
        const pixels = element.getContext("2d")!.getImageData(0, 0, element.width, element.height).data;
        const colors = new Set<number>();
        for (let i = 0; i < pixels.length; i += 4)
          colors.add((pixels[i] << 16) | (pixels[i + 1] << 8) | pixels[i + 2]);
        return colors.size;
      }), { timeout: 60_000 }).toBeGreaterThan(4);
      await canvas.focus();
      await page.keyboard.press("Enter", { delay: 100 });
      // Preserve the actual game's initial screen for visual inspection.
      await page.screenshot({ path: join(screenshots, `${id}-${test.info().project.name}.png`) });
      await quitDosAndCheck(page, `DOS_${id}`);
    } catch (error) {
      await test.info().attach(`${id}-terminal`, { body: await terminalText(), contentType: "text/plain" });
      throw error;
    }
  }
});
