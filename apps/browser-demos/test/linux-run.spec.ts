import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { setInternalsOpen } from "./support/dock";
import { bootStoredComputer, configureNewComputer } from "./support/computer-library";
import { runTerminalCommand } from "./support/terminal-command";

const manifestPath = resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json");
const manifest: { packages: string[] } | undefined = existsSync(manifestPath)
  ? JSON.parse(readFileSync(manifestPath, "utf8")) : undefined;
const production = process.env.KANDELO_PLAYWRIGHT_SERVE_DIST === "1";
const { unkernelVersion } = JSON.parse(
  readFileSync(resolve(import.meta.dirname, "../../../host/src/linux/distros.json"), "utf8"),
) as { unkernelVersion: string };
const releasePath = "/__kandelo_linux_run/v" + unkernelVersion + "/";
const partialUrl = encodeURIComponent("/@kandelo-partial/image.kandelo-disk");

test("the installed linux-run package boots on first use and runs the shell demo @slow", async ({ page }) => {
  test.skip(!production && !manifest?.packages.includes("linux-run"), "requires a partial shell containing linux-run");
  test.setTimeout(650_000);
  await page.setViewportSize({ width: 1500, height: 1100 });
  const sdkRequests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("__kandelo_linux_run/")) sdkRequests.push(request.url());
  });

  const machineStatus = page.locator(".kdock-status-text");
  if (production) {
    await page.goto("/");
    // The landing page starts a computer of its own. Switching during its
    // source staging can cancel the codec before its OPFS close is confirmed.
    await expect(machineStatus).toHaveAttribute("data-status", "running", { timeout: 180_000 });
    const initial = new URL(page.url()).searchParams.get("computer");
    expect(initial).toBeTruthy();
    await configureNewComputer(page, "shell");
    await page.getByRole("button", { name: "Create and boot", exact: true }).click();
    await expect.poll(() => new URL(page.url()).searchParams.get("computer"), { timeout: 60_000 }).not.toBe(initial);
  } else {
    await page.goto("/?vfs=" + partialUrl + "&profile=shell&linuxRun=1");
  }
  await expect(machineStatus).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  const rows = page.locator(".kshell-host:visible .xterm-rows").first();
  await expect.poll(() => rows.textContent(), { timeout: 120_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);

  await page.getByTitle("More tools and help").click();
  await page.getByTestId("open-credits").click();
  const credits = page.getByTestId("credits-dialog");
  const linuxCredits = credits.locator("section", { hasText: "Optional Linux support" });
  for (const name of ["Unkernel", "Alpine Linux", "Debian"]) {
    await expect(linuxCredits.getByRole("link", { name, exact: true })).toBeVisible();
  }
  if (production) {
    const notices = credits.locator("section", { hasText: "Third-party license notices" });
    const sources = notices.getByRole("link", { name: "Linux support source code and licenses" });
    await expect(sources).toHaveAttribute("href", releasePath + "source/");
    const index = await page.request.get(releasePath + "source/");
    expect(index.ok()).toBe(true);
    const sourceLinks = await index.text();
    expect(sourceLinks).toMatch(/href="debian-[a-zA-Z0-9_.-]+"/);
    const archive = /href="(unkernel-[a-zA-Z0-9_.-]+\.tar\.gz)"/.exec(sourceLinks)?.[1];
    expect(archive).toBeDefined();
    const archiveHeader = await page.request.get(releasePath + "source/" + archive, {
      headers: { Range: "bytes=0-63", "Accept-Encoding": "gzip" },
    });
    expect(archiveHeader.status()).toBe(206);
    expect(archiveHeader.headers()["content-encoding"]).toBeUndefined();
    const archiveBytes = await archiveHeader.body();
    expect(archiveBytes).toHaveLength(64);
    expect([...archiveBytes.subarray(0, 2)]).toEqual([0x1f, 0x8b]);
    const response = await page.request.get(releasePath + "alpine.erofs", {
      headers: { Range: "bytes=548864-679935", "Accept-Encoding": "gzip" },
    });
    expect(response.status()).toBe(206);
    expect(response.headers()["content-range"]).toMatch(/^bytes 548864-679935\//);
    expect(response.headers()["content-encoding"]).toBeUndefined();
    expect((await response.body()).length).toBe(131072);
  }
  await page.keyboard.press("Escape");
  await expect(credits).toBeHidden();
  expect(sdkRequests).toEqual([]);

  await runTerminalCommand(page, 'linux-run uname -m </dev/null; test "$?" -eq 127', /run linux-run --enable/);
  await runTerminalCommand(page, "linux-run --status", /Linux consent: unset/);
  expect(sdkRequests).toEqual([]);

  const terminal = page.getByRole("textbox", { name: "Terminal input" }).first();
  await terminal.focus();
  await page.keyboard.insertText("linux-run uname -m");
  await page.keyboard.press("Enter");
  await expect.poll(() => rows.textContent()).toContain("Enable Linux for this user?");
  expect(sdkRequests).toEqual([]);
  await page.keyboard.insertText("y");
  await page.keyboard.press("Enter");
  await expect.poll(() => rows.textContent(), { timeout: 180_000 }).toMatch(/aarch64[\s\S]*maker@[^$]*\$\s*$/);
  expect(sdkRequests.some((url) => url.endsWith("/alpine.erofs"))).toBe(true);
  if (production) {
    for (const url of sdkRequests) expect(new URL(url).pathname.startsWith(releasePath)).toBe(true);
  }

  const mirrorsUrl = "https://dl-cdn.alpinelinux.org/alpine/MIRRORS.txt";
  const mirrorReachable = await fetch(mirrorsUrl, { method: "HEAD", signal: AbortSignal.timeout(10_000) })
    .then(response => response.ok, () => false);
  if (mirrorReachable) {
    await runTerminalCommand(page, [
      `linux-run sh -ec 'wget -qO /tmp/alpine-mirrors "$1";`,
      "grep -m1 -F dl-cdn.alpinelinux.org/alpine/ /tmp/alpine-mirrors'",
      `linux-run '${mirrorsUrl}' </dev/null`,
    ].join(" "), /dl-cdn\.alpinelinux\.org\/alpine\//);
  } else {
    test.info().annotations.push({ type: "network", description: "Alpine's HTTPS mirror is unavailable from this host" });
  }
  await runTerminalCommand(page,
    "if linux-run nc -w 2 linux-run-network.test 22 </dev/null; then exit 1; fi");

  const demo = readFileSync(resolve(import.meta.dirname, "fixtures/linux-run-demo.sh"), "utf8").trimEnd().split("\n");
  await runTerminalCommand(page, ": > /tmp/linux-run-demo.sh");
  for (let start = 0; start < demo.length; start += 12) {
    await runTerminalCommand(page, "cat >> /tmp/linux-run-demo.sh <<'KANDELO_EOF'\n" +
      demo.slice(start, start + 12).join("\n") + "\nKANDELO_EOF");
  }
  const result = await runTerminalCommand(page,
    "cd /tmp && sh linux-run-demo.sh > linux-run-demo.log 2>&1; cat linux-run-demo.log | grep -E 'FAIL|checks'",
    undefined, 210_000);
  expect(result.output).toContain("demo: all checks passed");
  await runTerminalCommand(page, "command -v uname; readlink \"$HOME/.local/share/linux-run/current\"", /\/bin\/uname[\s\S]*alpine/);
  await runTerminalCommand(page, "linux-run --list-distros", /alpine[\s\S]*debian/);
  await runTerminalCommand(page, "linux-run --distro debian grep '^ID=' /etc/os-release </dev/null", /ID=debian/);

  await runTerminalCommand(page,
    "echo Kandelo > ~/linux-run-note; linux-run sh -c 'echo Linux >> /home/maker/linux-run-note' </dev/null && cat ~/linux-run-note",
    /Kandelo[\s\S]*Linux/);

  await terminal.focus();
  await page.keyboard.insertText("seq 1 200 | linux-run less");
  await page.keyboard.press("Enter");
  await expect.poll(() => rows.textContent(), { timeout: 45_000 }).toContain("standard input");
  await page.keyboard.insertText("q");
  await expect.poll(() => rows.textContent(), { timeout: 45_000 }).toMatch(/maker@[^$]*\$\s*$/);
  const memoryRow = page.getByRole("row").filter({ hasText: "kandelo.linux.configuredMemoryBytes" });
  await setInternalsOpen(page, true);
  await page.getByRole("tab", { name: "Config", exact: true }).click();
  await expect(memoryRow.getByRole("cell").last()).toHaveText("1073741824");
  await setInternalsOpen(page, false);

  await runTerminalCommand(page,
    "linux-run sudo sh -c 'echo saved-alpine > /etc/linux-run-check' </dev/null");
  await runTerminalCommand(page, "linux-run --shutdown", /alpine is stopped/);
  await runTerminalCommand(page,
    'test "$(stat -c %a "$HOME/.local/share/linux-run/alpine/disk.img")" = 600');
  await runTerminalCommand(page,
    "linux-run --distro debian test ! -e /etc/linux-run-check </dev/null");
  await runTerminalCommand(page,
    "linux-run grep -Fx saved-alpine /etc/linux-run-check </dev/null", /saved-alpine/);
  await runTerminalCommand(page, "linux-run --shutdown", /alpine is stopped/);
  await runTerminalCommand(page, "linux-run --distro debian --shutdown", /debian is stopped/);
  await setInternalsOpen(page, true);
  await expect(memoryRow.getByRole("cell").last()).toHaveText("0");
  await setInternalsOpen(page, false);

  if (production) {
    const computer = new URL(page.url()).searchParams.get("computer");
    if (!computer) throw new Error("Expected a computer in the Library");
    await runTerminalCommand(page,
      "linux-run sudo sh -c 'echo saved-on-restart > /etc/linux-run-computer-check' </dev/null");
    await page.getByRole("button", { name: "Library", exact: true }).click();
    await bootStoredComputer(page, computer);
    await expect(page.locator(".kmprogress-overlay")).toBeVisible({ timeout: 30_000 });
    await expect(page.locator(".kmprogress-card")).toHaveCount(0, { timeout: 180_000 });
    await expect(machineStatus).toHaveAttribute("data-status", "running", { timeout: 180_000 });
    expect(new URL(page.url()).searchParams.get("computer")).toBe(computer);
    await expect.poll(() => rows.textContent(), { timeout: 120_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
    await runTerminalCommand(page,
      "linux-run grep -Fx saved-on-restart /etc/linux-run-computer-check </dev/null", /saved-on-restart/);
    await runTerminalCommand(page, "linux-run --shutdown", /alpine is stopped/);
  }
});
