/**
 * The Doom and Quake demos' game data are files of the image that stay at
 * their publisher's web address until a program opens them. The page installs
 * nothing.
 *
 * Runs against the partial image of this worktree, when that one has the games
 * (`./run.sh partial shell fbdoom tyrquake lhasa unzip`), and skips a game
 * whose publisher cannot be reached.
 */
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  DOOM_WAD_SHA256, DOOM_WAD_URL, QUAKE_ZIP_SHA256, QUAKE_ZIP_URL,
} from "../../../web-libs/kandelo-session/src/demo-guides";
import { expect, type Locator, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

const demo = resolve(import.meta.dirname, "../../../local-binaries/partial/demo.json");
const profiles: Record<string, unknown> = existsSync(demo) ? JSON.parse(readFileSync(demo, "utf8")).profiles ?? {} : {};
const GAMES = [
  { profile: "doom", url: DOOM_WAD_URL, sha256: DOOM_WAD_SHA256, path: "/usr/share/doom/doom1.wad", bytes: 4196020 },
  { profile: "quake", url: QUAKE_ZIP_URL, sha256: QUAKE_ZIP_SHA256, path: "/usr/share/quake/quake106.zip", bytes: 9094045 },
].filter(game => game.profile in profiles);

test.skip(GAMES.length === 0, "this worktree's partial image has neither Doom nor Quake");
test.use({ actionTimeout: 30_000 });

const PARTIAL = "/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=";

async function reachable(url: string) {
  return fetch(url, { method: "HEAD" }).then(response => response.ok, () => false);
}

async function prompt(page: Page) {
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  // Logging in discards what was typed before the first prompt.
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 60_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
}

/** Count distinct colors, up to 9; a blank canvas has one. */
function distinctColors(canvas: Locator): Promise<number> {
  return canvas.evaluate((el: HTMLCanvasElement) => {
    const data = el.getContext("2d")?.getImageData(0, 0, el.width, el.height).data ?? [];
    const seen = new Set<number>();
    for (let i = 0; i < data.length && seen.size < 9; i += 4) seen.add((data[i] << 16) | (data[i + 1] << 8) | data[i + 2]);
    return seen.size;
  });
}

for (const game of GAMES) {
  const name = game.path.split("/").at(-1)!;

  test(`${name} is downloaded when a program first reads it, and reads the same after the computer starts again`, async ({ page, context }) => {
    test.setTimeout(300_000);
    test.skip(!await reachable(game.url), `${new URL(game.url).host} cannot be reached`);
    const downloads: string[] = [];
    context.on("request", request => { if (request.url().includes(name)) downloads.push(request.url()); });
    await page.goto(`${PARTIAL}shell`);
    await prompt(page);
    const size = await runTerminalCommand(page, `stat -c %s ${game.path}`);
    expect(size.output.trim()).toBe(String(game.bytes));
    expect(downloads).toEqual([]);
    const read = await runTerminalCommand(page, `sha256sum ${game.path} ${game.path}`);
    expect(read.output).toContain(game.sha256);
    expect(downloads.length).toBeGreaterThan(0);

    // The disk holds the file's name, size and digest, not its bytes.
    await page.goto(page.url());
    await prompt(page);
    const again = await runTerminalCommand(page, `sha256sum ${game.path}`);
    expect(again.output).toContain(game.sha256);
  });

  test(`a new ${game.profile} computer draws its first scene`, async ({ page }) => {
    test.setTimeout(600_000);
    test.skip(!await reachable(game.url), `${new URL(game.url).host} cannot be reached`);
    await page.goto(`${PARTIAL}${game.profile}`);
    const canvas = page.locator("canvas.kframebuffer-canvas").first();
    await expect(canvas).toBeVisible({ timeout: 300_000 });
    await expect.poll(() => distinctColors(canvas), { timeout: 240_000, intervals: [2_000] }).toBeGreaterThan(8);
  });
}
