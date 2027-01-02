import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { test } from "./support/persistent-page";
import { computerUrl, vfsImageUrlForProduct } from "./support/kandelo-computer";
import { configureNewComputer, currentComputerMetadata } from "./support/computer-library";
import { runTerminalCommand } from "./support/terminal-command";

for (const product of ["browser-lamp", "browser-wordpress-family"]) {
  test(`the browser keeps the filesystem layout of ${product}`, async ({ page, baseURL }) => {
    const imageUrl = await vfsImageUrlForProduct(page, product);
    await page.goto("/trap-signal-test.html");
    const result = await page.evaluate(async ({ imageUrl, workerUrl }) => {
      const worker = new Worker(workerUrl, { type: "module" });
      try {
        return await new Promise<{
          error?: string; profile: string; helper: { mode: number; uid: number; gid: number };
          helperSource: string; service: string; phpFpm: string;
          sqliteSite: string | null; mariadbSite: string | null;
          directories: Array<{ path: string; mode: number; uid: number; gid: number }>;
        }>((resolve, reject) => {
          worker.onmessage = event => resolve(event.data);
          worker.onerror = event => reject(new Error(event.message));
          worker.postMessage({ imageUrl });
        });
      } finally { worker.terminate(); }
    }, { imageUrl, workerUrl: new URL("/test/fixtures/composed-filesystem-layout-worker.ts", baseURL).href });
    expect(result.error).toBeUndefined();
    expect(result.helper).toMatchObject({ uid: 0, gid: 0 });
    expect(result.helper.mode & 0o7777).toBe(0o755);
    expect(result.helperSource).toContain("/run/mysqld/mysql.sock");
    expect(result.service).toContain("command = /bin/sh /usr/libexec/kandelo/mariadb-ready");
    // The family's SQLite site must not wait for MariaDB, so only the other
    // site's web server does. One PHP-FPM serves both.
    for (const service of [result.phpFpm, result.sqliteSite]) {
      if (service === null) continue;
      if (product === "browser-lamp") expect(service).toContain("depends-on = mariadb-ready");
      else expect(service).not.toContain("mariadb-ready");
    }
    if (product === "browser-lamp") expect(result.mariadbSite).toBeNull();
    else expect(result.mariadbSite).toContain("depends-on = mariadb-ready");
    expect(result.directories.map(({ path }) => path)).toEqual([
      "/var/lib/mysql", "/var/lib/mysql/mysql", "/var/tmp/mysql",
      "/var/lib/mysql/test", "/var/log/mysql", "/run/mysqld",
    ]);
    for (const dir of result.directories) {
      expect(dir, dir.path).toMatchObject({ uid: 101, gid: 101 });
      expect(dir.mode & 0o177777, dir.path).toBe(0o040775);
    }
  });
}

test("the main shell uses FHS command paths and preserves the correct state across reboot", async ({ page }, testInfo) => {
  test.setTimeout(360_000);
  const expected = createHash("sha256").update(readFileSync(resolveBinary("programs/wasm32/shell.kandelo-disk"))).digest("hex");
  const response = await page.request.get(await vfsImageUrlForProduct(page, "browser-main-shell"));
  expect(response.ok()).toBe(true);
  expect(createHash("sha256").update(await response.body()).digest("hex")).toBe(expected);

  await page.goto(await computerUrl(page, "shell"), { waitUntil: "domcontentloaded" });
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  // 2026-12-03: Test reboot durability on an explicitly saved Library disk.
  await configureNewComputer(page, "shell", "Filesystem layout test");
  await page.getByRole("radio", { name: "Saved on this device", exact: true }).check();
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await expect(page.getByRole("button", { name: /^Current computer: Filesystem layout test.*Running$/ }))
    .toBeVisible({ timeout: 180_000 });
  const saved = await currentComputerMetadata(page);
  expect(saved.retention).toBe("saved");
  await expect(page.locator(".xterm-rows").first()).toContainText(/maker@[^:\s]+:[^\r\n]*\$ ?/, { timeout: 120_000 });
  // mandoc's `man -w` lists every page that names the command, so it also
  // lists bash's builtins(1), whose NAME line names `kill`. The page `man
  // kill` shows must still be the standalone command's kill(1).
  await runTerminalCommand(page,
    "ok=1; for path in /bin/*; do name=${path##*/}; [[ ! -e /usr/bin/$name ]] || ok=0; done; " +
    "[[ $(type -P bash) == /bin/bash && $(type -P grep) == /bin/grep && " +
    "$(type -P make) == /usr/bin/make && $(type -P git) == /usr/bin/git && " +
    "$(type -P dmesg) == /bin/dmesg && $(type -P kill) == /bin/kill && $ok == 1 ]] && " +
    '/bin/kill -0 "$$" && man -w kill | grep -qx /usr/share/man/man1/kill.1 && ' +
    '[[ $(man kill) == "$(mandoc /usr/share/man/man1/kill.1)" ]] && ' +
    "printf 'FHS_COMMAND_PATHS_OK\\n'", "FHS_COMMAND_PATHS_OK");

  const marker = `fhs-${Date.now()}`;
  await runTerminalCommand(page,
    `[[ $(readlink /var/run) == /run && $(stat -c %u:%g:%a /run/user/1000) == 1000:1000:700 ]] && ` +
    `printf 'retained\\n' > /var/tmp/${marker} && ` +
    `printf 'transient\\n' > /var/run/user/1000/${marker} && sync && ` +
    `printf 'FHS_STATE_SAVED\\n'`, "FHS_STATE_SAVED");
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  expect((await currentComputerMetadata(page)).id).toBe(saved.id);
  await expect(page.locator(".xterm-rows").first()).toContainText(/maker@[^:\s]+:[^\r\n]*\$ ?/, { timeout: 120_000 });
  await runTerminalCommand(page,
    `[[ $(cat /var/tmp/${marker}) == retained && ! -e /run/user/1000/${marker} && ` +
    `-w /run/user/1000 && $(readlink /var/run) == /run ]] && ` +
    `printf 'FHS_REBOOT_OK\\n'`, "FHS_REBOOT_OK");
  await runTerminalCommand(page,
    "command -v bash grep make git; ls -ld /bin /usr/bin /usr/local /var/tmp /run/user/1000; " +
    "printf 'FHS_LAYOUT_VERIFIED\\n'", "FHS_LAYOUT_VERIFIED");
  await page.screenshot({ path: resolve(import.meta.dirname, `../../../.scratch/fhs-layout-${testInfo.project.name}.png`) });
});
